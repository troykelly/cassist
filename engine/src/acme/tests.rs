// SPDX-License-Identifier: Apache-2.0
//! Everything here is synthetic, and stays on this computer.

use super::*;
use crate::{lan_service::PlainHttp, local_player::Scratch};
use servers::{pem, problem, Canned, Death, Servers, NOW, TOKEN};
use std::{
    fs::{self, File},
    net::TcpListener,
    os::unix::fs::{MetadataExt, PermissionsExt},
    sync::atomic::{AtomicU64, Ordering},
};
use times::{DAY, HOUR, MINUTE};

mod pebble;
mod servers;

const NAME: &str = "cassist.example.com";
const ADDRESS: [u8; 4] = [192, 168, 1, 20];

/// One computer: its disk, its clock, and what the listener shows.
struct Home {
    folder: Scratch,
    servers: Arc<Servers>,
    clock: Arc<AtomicU64>,
    web: Arc<WebName>,
    challenge: Arc<Challenge>,
}

impl Home {
    fn new() -> Self {
        let folder = Scratch::new();
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            folder,
            servers: Servers::start(),
            clock: Arc::new(AtomicU64::new(NOW)),
            web: Arc::default(),
            challenge: Arc::default(),
        }
    }

    fn parts(&self) -> Parts {
        Parts {
            folder: File::open(&self.folder.0).unwrap().into(),
            owner: fs::metadata(&self.folder.0).unwrap().uid(),
            web: Arc::clone(&self.web),
            challenge: Arc::clone(&self.challenge),
            address: ADDRESS.into(),
        }
    }

    fn world(&self) -> World {
        let clock = Arc::clone(&self.clock);
        World {
            now: Box::new(move || Some(clock.load(Ordering::SeqCst))),
            second: Duration::from_millis(1),
            dns: Dns {
                resolvers: vec![self.servers.dns],
                port: self.servers.dns.port(),
            },
            provider: Some((self.servers.url("/cf"), self.servers.root.clone())),
        }
    }

    /// Reads the disk, as a start does.
    fn worker(&self) -> Worker {
        Worker::open(self.parts(), self.world())
    }

    fn request(&self) -> Request {
        Request {
            name: NAME.into(),
            method: Method::Dns,
            provider: Some("cloudflare".into()),
            settings: BTreeMap::from([("token".into(), Hidden::from(TOKEN.to_owned()))]),
            directory: Some(self.servers.url("/dir")),
            root: Some(self.servers.root.clone()),
            customer: None,
            write_address: false,
            agree_terms: true,
        }
    }

    fn wait(&self, seconds: u64) {
        self.clock.fetch_add(seconds, Ordering::SeqCst);
        self.servers.lock().now += seconds;
    }

    fn file(&self) -> String {
        fs::read_to_string(self.folder.0.join("web.json")).unwrap()
    }

    /// With a certificate already.
    async fn ready(&self) -> Worker {
        let mut worker = self.worker();
        worker.set(self.request()).unwrap();
        worker.look().await;
        assert_eq!(state(&worker), "active", "{:?}", worker.describe());
        worker
    }
}

fn state(worker: &Worker) -> &'static str {
    worker.describe().state
}

fn code(worker: &Worker) -> Option<&'static str> {
    worker.describe().problem.map(|problem| problem.code)
}

fn leaf(worker: &Worker) -> Vec<u8> {
    worker.stored.certificate.as_ref().unwrap().chain[0].clone()
}

fn block_on<T>(work: impl std::future::Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let limit = Duration::from_secs(120);
    runtime.block_on(async { tokio::time::timeout(limit, work).await.expect("timed out") })
}

#[test]
fn gets_a_certificate_keeps_it_and_cleans_up() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.worker();
        assert_eq!(worker.describe().state, "self_made");
        worker.look().await;
        assert_eq!(home.servers.count(""), 0, "nothing before the owner asks");

        home.servers.lock().dns_lags = 2;
        home.servers.lock().dns_cuts = true;
        worker.set(home.request()).unwrap();
        assert_eq!(state(&worker), "working");
        assert_eq!(home.web.name().as_deref(), Some(NAME));
        worker.look().await;
        let view = worker.describe();
        assert_eq!((view.state, view.problem), ("active", None));
        assert_eq!(view.last_renewal, Some(NOW * 1000));
        assert_eq!(view.secrets, ["token"]);
        assert!(!view.cleaning_up);
        assert!(home.servers.lock().records.is_empty());
        assert_eq!(home.web.shown(), Some(leaf(&worker)));

        let file = home.folder.0.join("web.json");
        assert_eq!(fs::metadata(file).unwrap().mode() & 0o7777, 0o600);
        // What the screen or a log could see.
        let shown = format!("{view:?} {}", serde_json::to_string(&view).unwrap());
        assert!(!shown.contains(TOKEN));

        // A restart shows it at once and asks nobody for a new one.
        drop(worker);
        home.web.clear();
        let mut worker = home.worker();
        assert_eq!(home.web.shown(), Some(leaf(&worker)));
        worker.look().await;
        assert_eq!(home.servers.lock().orders.len(), 1);
    });
}

#[test]
fn renews_in_time_with_a_new_key_and_names_the_old_one() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.ready().await;
        let before = worker.stored.certificate.clone().unwrap();
        home.wait(50 * DAY);
        worker.look().await;
        assert_eq!(leaf(&worker), before.chain[0]);
        home.wait(10 * DAY);
        worker.look().await;
        let after = worker.stored.certificate.clone().unwrap();
        assert_ne!(after.chain[0], before.chain[0]);
        assert_ne!(*after.key.0, *before.key.0);
        assert_eq!(home.web.shown(), Some(after.chain[0].clone()));
        let servers = home.servers.lock();
        assert_eq!((servers.orders.len(), servers.accounts.len()), (2, 1));
        assert!(servers.orders[0].replaces.is_none() && servers.orders[1].replaces.is_some());
        assert!(servers.records.is_empty());
    });
}

#[test]
fn a_refused_hint_about_the_old_one_does_not_stop_a_renewal() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.ready().await;
        home.wait(61 * DAY);
        let refusal = problem(409, "alreadyReplaced", "");
        home.servers.say("POST /order", refusal);
        worker.look().await;
        assert_eq!(state(&worker), "active");
        assert_eq!(home.servers.lock().orders.len(), 2);
        assert!(home.servers.lock().orders[1].replaces.is_none());
    });
}

#[test]
fn asks_the_authority_when_to_renew_but_not_all_the_time() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.ready().await;
        // 20 to 21 days after the start, much earlier than by its own dates.
        home.servers.lock().window = Some(("2027-02-04T08:00:00Z", "2027-02-05T08:00:00Z"));
        home.wait(DAY + HOUR);
        worker.look().await;
        let asked = home.servers.count("GET /ari");
        for _ in 0..5 {
            worker.look().await;
        }
        assert_eq!(home.servers.count("GET /ari"), asked);
        let renewal = worker.describe().next_renewal.unwrap() / 1000;
        assert!((NOW + 20 * DAY..=NOW + 21 * DAY).contains(&renewal));
        home.wait(renewal - NOW - DAY - HOUR);
        worker.look().await;
        assert_eq!(home.servers.lock().orders.len(), 2);
    });
}

/// Ends the first attempt at every single save and request, and starts again from what
/// is on the disk.
#[test]
fn an_attempt_can_end_anywhere() {
    block_on(async {
        let whole = Home::new();
        whole.ready().await;
        let requests = whole.servers.lock().requests.len();
        assert!(requests > 15);
        let mut cases: Vec<_> = (0..12).map(|save| (Some(save), None)).collect();
        for at in 0..requests {
            cases.push((None, Some((at, Death::Before))));
            cases.push((None, Some((at, Death::After))));
        }
        let mut died = 0;
        for (save, request) in cases {
            let home = Home::new();
            let mut worker = home.worker();
            worker.set(home.request()).unwrap();
            let is_dead = &home.servers.is_dead;
            worker.store.dies_after = save.map(|save| (save, Arc::clone(is_dead)));
            home.servers.lock().dies_at = request;
            // Whatever it still does after its death reaches nobody.
            let disk = home.file();
            worker.look().await;
            if !is_dead.load(Ordering::SeqCst) {
                assert!(save.is_some(), "{request:?}");
                continue;
            }
            died += 1;
            assert!(disk.contains(TOKEN));
            drop(worker);

            is_dead.store(false, Ordering::SeqCst);
            home.servers.lock().dies_at = None;
            home.web.clear();
            let mut worker = home.worker();
            for _ in 0..3 {
                home.wait(HOUR);
                worker.look().await;
            }
            let what = format!("{save:?} {:?}", request.map(|(at, _)| at));
            assert_eq!(state(&worker), "active", "{what}: {:?}", code(&worker));
            let servers = home.servers.lock();
            assert!(servers.records.is_empty(), "{what}: a record was forgotten");
            // One at most is lost: if its answer never came or could not be saved.
            assert!(
                servers.orders.len() <= 2,
                "{what}: {}",
                servers.orders.len()
            );
            assert_eq!(servers.accounts.len(), 1, "{what}");
        }
        assert!(died > 2 * requests);
    });
}

#[test]
fn a_wrong_token_costs_no_try_at_the_authority() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.worker();
        let mut request = home.request();
        let wrong = Hidden::from("wrong-token".to_owned());
        request.settings.insert("token".into(), wrong);
        worker.set(request).unwrap();
        for (failures, pause) in [(1, MINUTE), (2, 10 * MINUTE), (3, 100 * MINUTE), (4, DAY)] {
            worker.look().await;
            assert_eq!(
                (state(&worker), code(&worker)),
                ("failed", Some("token_refused"))
            );
            assert_eq!(worker.stored.failures.count, failures);
            // Not earlier, whatever happens.
            let asked = home.servers.count("");
            home.wait(pause - 1);
            worker.look().await;
            assert_eq!(home.servers.count(""), asked);
            home.wait(pause / 4 + 1);
        }
        assert_eq!(home.servers.count("GET /dir"), 0);
        // The right one is tried at once.
        worker.set(home.request()).unwrap();
        worker.look().await;
        assert_eq!(state(&worker), "active");

        // A token for another domain.
        let mut request = home.request();
        request.name = "cassist.example.org".into();
        worker.set(request).unwrap();
        worker.look().await;
        assert_eq!(code(&worker), Some("zone_not_found"));
        assert!(home.web.shown().is_none());
    });
}

#[test]
fn leaves_a_server_alone_for_as_long_as_it_asks() {
    block_on(async {
        for (route, answer, wait) in [
            (
                "POST /order",
                problem(429, "rateLimited", "Retry-After: 7200\r\n"),
                2 * HOUR,
            ),
            (
                "GET /dir",
                problem(503, "", "Retry-After: 7200\r\n"),
                2 * HOUR,
            ),
            ("POST /order", problem(429, "rateLimited", ""), HOUR),
            // Nobody obeys this for years.
            (
                "POST /order",
                problem(429, "rateLimited", "Retry-After: 99999999999\r\n"),
                8 * DAY,
            ),
            ("GET /cf/zones", problem(429, "", ""), 5 * MINUTE),
        ] {
            let home = Home::new();
            let mut worker = home.worker();
            worker.set(home.request()).unwrap();
            home.servers.say(route, answer);
            worker.look().await;
            assert_eq!(code(&worker), Some("asked_to_wait"), "{route}");
            let next = worker.describe().next_try.unwrap() / 1000;
            assert!((NOW + wait..=NOW + wait + 60).contains(&next), "{route}");
            let asked = home.servers.count("");
            home.wait(wait - 1);
            // Not even if the owner is impatient, or after a restart.
            worker.retry().unwrap();
            worker.look().await;
            worker.set(home.request()).unwrap();
            worker.look().await;
            drop(worker);
            let mut worker = home.worker();
            worker.look().await;
            assert_eq!(home.servers.count(""), asked, "{route}");
            home.wait(2 + MINUTE);
            worker.look().await;
            assert_eq!(state(&worker), "active", "{route}");
        }
    });
}

fn plain(status: u16, body: impl Into<Vec<u8>>) -> Canned {
    Canned {
        status,
        headers: String::new(),
        body: body.into(),
    }
}

/// Whatever a server answers, the certificate in use stays, nothing panics, and the next
/// attempt works.
#[test]
fn survives_hostile_answers() {
    let order = |change: fn(&mut serde_json::Value)| {
        let mut order = serde_json::json!({
            "status": "pending", "identifiers": [{"type": "dns", "value": NAME}],
            "authorizations": ["https://127.0.0.1:1/a"], "finalize": "https://127.0.0.1:1/f",
        });
        change(&mut order);
        Canned {
            status: 201,
            headers: "Location: https://127.0.0.1:1/order\r\n".into(),
            body: order.to_string().into(),
        }
    };
    let nested = "[".repeat(100_000);
    let mut cases = vec![
        ("GET /dir", plain(200, "")),
        ("GET /dir", plain(200, "{}")),
        ("GET /dir", plain(200, nested.clone())),
        ("GET /dir", plain(200, vec![b' '; 300 * 1024])),
        ("GET /dir", plain(200, vec![0xff; 100])),
        (
            "GET /dir",
            plain(
                200,
                r#"{"newNonce":"http://a/","newAccount":"file:///x","newOrder":"x"}"#,
            ),
        ),
        (
            "GET /dir",
            Canned {
                status: 302,
                headers: "Location: https://127.0.0.1:1/\r\n".into(),
                body: vec![],
            },
        ),
        (
            "HEAD /nonce",
            Canned {
                status: 200,
                headers: "Replay-Nonce: \"},{\"\r\n".into(),
                body: vec![],
            },
        ),
        ("POST /order", plain(201, "{}")),
        ("POST /order", order(|_| {})),
        (
            "POST /order",
            order(|order| order["authorizations"] = serde_json::json!([])),
        ),
        (
            "POST /order",
            order(|order| order["status"] = "surprise".into()),
        ),
        (
            "POST /order",
            order(|order| order["identifiers"][0]["value"] = "evil.example.com".into()),
        ),
        (
            "POST /order",
            order(|order| order["authorizations"] = vec!["https://127.0.0.1:1/a"; 5000].into()),
        ),
        (
            "POST /authz",
            plain(200, r#"{"status":"pending","challenges":[]}"#),
        ),
        (
            "POST /authz",
            plain(
                200,
                r#"{"status":"pending","challenges":[{"type":"dns-01","url":"https://127.0.0.1:1/","token":"../../../../../../etc"}]}"#,
            ),
        ),
        ("POST /final", problem(500, "serverInternal", "")),
        ("POST /cert", plain(200, "")),
        (
            "POST /cert",
            plain(
                200,
                "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
            ),
        ),
        ("GET /cf/zones", plain(200, "nonsense")),
        (
            "GET /cf/zones",
            plain(200, r#"{"success":false,"result":null}"#),
        ),
        (
            "GET /cf/zones?name=example.com",
            plain(
                200,
                r#"{"success":true,"result":[{"id":"../../user","name":"example.com"}]}"#,
            ),
        ),
        ("POST /cf/zones", plain(500, "")),
    ];
    for kind in [
        "unauthorized",
        "externalAccountRequired",
        "malformed",
        "\u{202e}x",
    ] {
        cases.push(("POST /order", problem(403, kind, "")));
    }
    block_on(async {
        for (at, (route, answer)) in cases.into_iter().enumerate() {
            let home = Home::new();
            let mut worker = home.ready().await;
            let before = leaf(&worker);
            home.wait(61 * DAY);
            // An order is tried again without the hint, so say it twice there.
            if matches!(route, "POST /order" | "HEAD /nonce") {
                let again = plain(answer.status, answer.body.clone());
                let again = Canned {
                    headers: answer.headers.clone(),
                    ..again
                };
                home.servers.say(route, again);
            }
            home.servers.say(route, answer);
            worker.look().await;
            let what = format!("{at} {route}");
            assert_eq!(state(&worker), "renewal_failed", "{what}");
            assert_eq!(home.web.shown(), Some(before), "{what}");
            let view = serde_json::to_string(&worker.describe()).unwrap();
            assert!(!view.contains("SECRET") && !view.contains(TOKEN), "{what}");
            home.servers.lock().canned.clear();
            // An order that leads nowhere is given up, but not at once.
            for _ in 0..5 {
                home.wait(DAY + DAY / 4);
                worker.look().await;
            }
            assert_eq!(state(&worker), "active", "{what}: {:?}", code(&worker));
            assert!(home.servers.lock().records.is_empty(), "{what}");
        }
    });
}

#[test]
fn refuses_a_certificate_for_another_key_or_name() {
    block_on(async {
        for name in [NAME, "other.example.com"] {
            let home = Home::new();
            let mut worker = home.worker();
            worker.set(home.request()).unwrap();
            let foreign = home.servers.foreign(name);
            home.servers.say("POST /cert", plain(200, foreign));
            worker.look().await;
            assert_eq!(code(&worker), Some("authority_failed"));
            assert!(home.web.shown().is_none());
        }
    });
}

#[test]
fn takes_a_new_number_or_account_if_the_old_one_is_unknown() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.ready().await;
        home.wait(61 * DAY);
        home.servers
            .say("POST /order", problem(400, "badNonce", ""));
        worker.look().await;
        assert_eq!(state(&worker), "active");
        // As a test authority does, which forgets everything from time to time.
        home.wait(61 * DAY);
        home.servers.lock().accounts.clear();
        worker.look().await;
        assert_eq!(state(&worker), "active", "{:?}", code(&worker));
        assert_eq!(home.servers.lock().accounts.len(), 1);
    });
}

#[test]
fn a_clock_that_is_wrong_does_no_lasting_harm() {
    block_on(async {
        let home = Home::new();
        home.clock.store(1000, Ordering::SeqCst);
        let mut worker = home.worker();
        worker.set(home.request()).unwrap();
        worker.look().await;
        assert_eq!(
            (home.servers.count(""), code(&worker)),
            (0, Some("clock_wrong"))
        );
        home.clock.store(NOW, Ordering::SeqCst);
        worker.look().await;
        assert_eq!((state(&worker), code(&worker)), ("active", None));

        // Ten years ahead: what the authority issues has ended by that clock.
        let before = leaf(&worker);
        home.clock.store(NOW + 3650 * DAY, Ordering::SeqCst);
        worker.look().await;
        assert_eq!(
            (state(&worker), code(&worker)),
            ("renewal_failed", Some("clock_wrong"))
        );
        assert_eq!(home.web.shown(), Some(before.clone()));
        // Back again: at once, not in ten years.
        home.clock.store(NOW + HOUR, Ordering::SeqCst);
        worker.look().await;
        assert_eq!((state(&worker), code(&worker)), ("active", None));
        // And back to before it was made.
        home.clock.store(NOW - 30 * DAY, Ordering::SeqCst);
        let orders = home.servers.lock().orders.len();
        worker.look().await;
        assert_eq!(home.servers.lock().orders.len(), orders);
        assert_eq!(home.web.shown(), Some(leaf(&worker)));
    });
}

#[test]
fn writes_the_proof_where_a_cname_leads() {
    block_on(async {
        let home = Home::new();
        {
            let mut servers = home.servers.lock();
            // The token is only for the second one.
            servers.zones = vec!["proofs.example.net"];
            servers.cnames = [
                (
                    "_acme-challenge.cassist.example.com",
                    "a.proofs.example.net",
                ),
                ("a.proofs.example.net", "b.proofs.example.net"),
            ]
            .into();
        }
        home.ready().await;
        assert!(home.servers.lock().records.is_empty());
        let asked = home.servers.count("GET /cf/zones?name=example.com");
        assert_eq!(asked, 0);

        // A circle ends.
        let home = Home::new();
        home.servers.lock().cnames = [(
            "_acme-challenge.cassist.example.com",
            "_acme-challenge.cassist.example.com",
        )]
        .into();
        let mut worker = home.worker();
        worker.set(home.request()).unwrap();
        worker.look().await;
        assert_eq!(code(&worker), Some("zone_not_found"));
    });
}

#[test]
fn says_what_is_wrong_with_dns_and_the_internet() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.worker();
        worker.set(home.request()).unwrap();
        home.servers.lock().dns_lags = usize::MAX;
        worker.look().await;
        assert_eq!(code(&worker), Some("dns_slow"));
        assert!(home.servers.lock().records.is_empty());
        // The same order goes on.
        home.servers.lock().dns_lags = 0;
        home.wait(2 * MINUTE);
        worker.look().await;
        assert_eq!(state(&worker), "active");
        assert_eq!(home.servers.lock().orders.len(), 1);

        home.servers.is_dead.store(true, Ordering::SeqCst);
        home.wait(61 * DAY);
        let mut request = home.request();
        request.directory = Some("https://127.0.0.1:1/dir".into());
        request.method = Method::Http;
        let _served = PlainHttp::start(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            "https://127.0.0.1:8443",
            Arc::clone(&home.web),
            Arc::clone(&home.challenge),
        );
        worker.set(request).unwrap();
        worker.look().await;
        assert_eq!(code(&worker), Some("no_internet"));
    });
}

#[test]
fn proves_the_name_over_http_if_the_owner_wants_that() {
    block_on(async {
        let home = Home::new();
        let mut request = home.request();
        request.method = Method::Http;
        request.provider = None;
        request.settings.clear();
        let mut worker = home.worker();
        worker.set(request).unwrap();
        worker.look().await;
        assert_eq!(
            code(&worker),
            Some("not_reachable"),
            "there is no such port"
        );
        assert_eq!(home.servers.count(""), 0);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        home.servers.lock().http = listener.local_addr().ok();
        let origin = "https://127.0.0.1:8443";
        let (web, challenge) = (Arc::clone(&home.web), Arc::clone(&home.challenge));
        let _served = PlainHttp::start(listener, origin, web, challenge).unwrap();
        worker.retry().unwrap();
        worker.look().await;
        assert_eq!(state(&worker), "active", "{:?}", code(&worker));
        assert_eq!(home.servers.count("GET /cf"), 0);
    });
}

/// An authority at home can give certificates for a day.
#[test]
fn an_order_whose_certificate_has_ended_is_given_up() {
    block_on(async {
        let home = Home::new();
        home.servers.lock().life = DAY;
        let mut worker = home.worker();
        worker.set(home.request()).unwrap();
        // The power fails when the certificate should be stored.
        home.servers.say("POST /cert", plain(500, ""));
        worker.look().await;
        assert_eq!(state(&worker), "failed");
        drop(worker);
        home.wait(3 * DAY);
        let mut worker = home.worker();
        for _ in 0..4 {
            worker.look().await;
            home.wait(2 * DAY);
        }
        worker.look().await;
        assert_eq!(state(&worker), "active", "{:?}", code(&worker));
        // With a short life, a failure is not followed by a pause of a day.
        home.wait(20 * HOUR);
        for _ in 0..5 {
            home.servers.say("GET /dir", plain(500, ""));
            home.servers.say("GET /dir", plain(500, ""));
            worker.look().await;
            let next = worker.describe().next_try.unwrap() / 1000;
            let now = home.clock.load(Ordering::SeqCst);
            assert!(next - now <= 2 * HOUR, "{}", next - now);
            home.servers.lock().canned.clear();
            home.wait(next - now);
        }
    });
}

#[test]
fn a_resolver_in_the_way_does_not_count_as_the_responsible_server() {
    block_on(async {
        let home = Home::new();
        {
            let mut servers = home.servers.lock();
            servers.dns_is_in_the_way = true;
            // It would go on saying "no such name" for longer than we wait.
            servers.dns_lags = usize::MAX;
        }
        home.ready().await;
    });
}

#[test]
fn a_cname_for_all_names_does_not_lead_the_proof_away() {
    block_on(async {
        let home = Home::new();
        home.servers.lock().wildcard = Some("home.dynamic.example.net");
        home.ready().await;
        // The token must be for the zone where it is written, all the same.
        let home = Home::new();
        home.servers.lock().wildcard = Some("home.dynamic.example.net");
        home.servers.lock().zones = vec!["example.org"];
        let mut worker = home.worker();
        worker.set(home.request()).unwrap();
        worker.look().await;
        assert_eq!(code(&worker), Some("zone_not_found"));
    });
}

#[test]
fn never_keeps_or_shows_a_key_that_came_with_a_root() {
    let home = Home::new();
    let mut worker = home.worker();
    let mut request = home.request();
    let key = pem("PRIVATE KEY", b"synthetic private key");
    let root = home.servers.root.clone();
    request.root = Some(format!("{key}{root}{key}"));
    worker.set(request).unwrap();
    assert_eq!(worker.describe().root, Some(root));
    assert!(!home.file().contains("PRIVATE"));
}

fn addresses(home: &Home) -> Vec<(String, String)> {
    let servers = home.servers.lock();
    let records = servers.records.iter();
    records
        .map(|one| (one.kind.clone(), one.content.clone()))
        .collect()
}

#[test]
fn keeps_the_address_of_the_name_right_and_touches_no_other() {
    let entry = |kind: &str, content: &str| (kind.to_owned(), content.to_owned());
    block_on(async {
        let home = Home::new();
        let mut request = home.request();
        request.write_address = true;
        let mut worker = home.worker();
        worker.set(request).unwrap();
        worker.look().await;
        assert_eq!(addresses(&home), [entry("A", "192.168.1.20")]);
        let asked = home.servers.count("");
        home.wait(HOUR);
        worker.look().await;
        assert!(home.servers.count("") <= asked + 2, "only the renewal info");

        // The computer gets another address.
        drop(worker);
        let start = |address: &str| {
            let mut parts = home.parts();
            parts.address = address.parse().unwrap();
            Worker::open(parts, home.world())
        };
        let mut worker = start("192.168.1.33");
        for _ in 0..2 {
            worker.look().await;
        }
        assert_eq!(addresses(&home), [entry("A", "192.168.1.33")]);
        drop(worker);
        let mut worker = start("fd00::1");
        for _ in 0..2 {
            worker.look().await;
        }
        assert_eq!(addresses(&home), [entry("AAAA", "fd00::1")]);

        // Everything of ours goes, and then the token too.
        worker.remove().unwrap();
        assert_eq!((state(&worker), home.web.name()), ("self_made", None));
        assert!(worker.describe().cleaning_up && home.file().contains(TOKEN));
        worker.look().await;
        assert!(addresses(&home).is_empty());
        assert!(!worker.describe().cleaning_up && !home.file().contains(TOKEN));

        // One that the owner made himself, as an address or as another name.
        for (kind, content, problem) in [
            ("A", "203.0.113.9", Some("name_in_use")),
            ("CNAME", "www.example.com", Some("name_in_use")),
            ("A", "192.168.1.20", None),
        ] {
            let home = Home::new();
            home.servers.lock().records.push(servers::Entry {
                id: "theirs".into(),
                name: NAME.into(),
                kind: kind.into(),
                content: content.into(),
            });
            let mut request = home.request();
            request.write_address = true;
            let mut worker = home.worker();
            worker.set(request).unwrap();
            worker.look().await;
            let view = worker.describe();
            assert_eq!(view.state, "active", "the certificate does not need it");
            assert_eq!(view.address_problem.map(|problem| problem.code), problem);
            worker.remove().unwrap();
            worker.look().await;
            assert_eq!(addresses(&home), [entry(kind, content)]);
        }
    });
}

/// A worker that wrote the address already.
async fn with_address(home: &Home) -> Worker {
    let mut worker = home.worker();
    worker.set(with_record(home)).unwrap();
    worker.look().await;
    assert_eq!(addresses(home).len(), 1);
    worker
}

fn with_record(home: &Home) -> Request {
    Request {
        write_address: true,
        ..home.request()
    }
}

#[test]
fn a_removal_that_fails_does_not_take_the_record_away_later() {
    block_on(async {
        let home = Home::new();
        let mut worker = with_address(&home).await;
        // Off and on again, and the removal in between fails.
        worker.set(home.request()).unwrap();
        home.servers.say("DELETE", plain(500, ""));
        worker.look().await;
        assert!(worker.describe().cleaning_up);
        worker.set(with_record(&home)).unwrap();
        for _ in 0..4 {
            home.wait(DAY);
            worker.look().await;
        }
        assert_eq!(addresses(&home).len(), 1);
        assert!(!worker.describe().cleaning_up);
        // It is still ours.
        worker.remove().unwrap();
        worker.look().await;
        assert!(addresses(&home).is_empty());

        // The same with an address that comes back.
        let home = Home::new();
        let mut worker = with_address(&home).await;
        home.servers.say("DELETE", plain(500, ""));
        worker.address = "192.168.1.33".parse().unwrap();
        worker.look().await;
        worker.look().await;
        assert_eq!(addresses(&home).len(), 2);
        worker.address = ADDRESS.into();
        for _ in 0..4 {
            home.wait(DAY);
            worker.look().await;
        }
        let expected = ("A".to_owned(), "192.168.1.20".to_owned());
        assert_eq!(addresses(&home), [expected]);
    });
}

#[test]
fn says_which_records_it_had_to_leave_behind() {
    block_on(async {
        // The token was revoked: no later try could work.
        let home = Home::new();
        let mut worker = with_address(&home).await;
        worker.remove().unwrap();
        home.servers.say("GET /cf/zones", problem(403, "", ""));
        worker.look().await;
        let view = worker.describe();
        assert_eq!((view.state, view.cleaning_up), ("self_made", false));
        let [left] = view.left_behind.as_slice() else {
            panic!("{view:?}");
        };
        assert_eq!((left.kind, left.value.as_str()), ("A", "192.168.1.20"));
        assert_eq!(
            (left.name.as_str(), left.provider.as_str()),
            (NAME, "cloudflare")
        );
        assert!(!home.file().contains(TOKEN));
        // It stays until the owner says so, whatever else he does.
        worker.set(home.request()).unwrap();
        worker.look().await;
        worker.remove().unwrap();
        worker.look().await;
        assert_eq!(worker.describe().left_behind.len(), 1);
        assert_eq!(worker.dismiss("nonsense").unwrap_err().code, "not_found");
        let id = left.id.clone().unwrap();
        worker.dismiss(&id).unwrap();
        assert!(worker.describe().left_behind.is_empty());
        assert_eq!(addresses(&home).len(), 1, "only the note is gone");

        // A new token helps the records that wait with the old one.
        let home = Home::new();
        let mut worker = with_address(&home).await;
        home.servers.say("DELETE", plain(500, ""));
        worker.set(home.request()).unwrap();
        worker.look().await;
        let old = Hidden::from("revoked".to_owned());
        worker.stored.leftovers[0]
            .values
            .insert("token".into(), old);
        home.wait(HOUR);
        worker.look().await;
        assert!(addresses(&home).is_empty());
        assert!(worker.describe().left_behind.is_empty());

        // An outage, however long, is no reason to give up. A refusal is, in the end.
        let home = Home::new();
        let mut worker = with_address(&home).await;
        worker.remove().unwrap();
        home.servers.is_dead.store(true, Ordering::SeqCst);
        for _ in 0..20 {
            home.wait(2 * DAY);
            worker.look().await;
        }
        assert!(worker.describe().cleaning_up);
        // Neither is an outage at the provider.
        home.servers.is_dead.store(false, Ordering::SeqCst);
        for _ in 0..8 {
            home.servers.say("DELETE", plain(503, ""));
            home.wait(2 * DAY);
            worker.look().await;
        }
        assert!(worker.describe().cleaning_up);
        // The pauses count also without a name.
        assert!(worker.next(home.clock.load(Ordering::SeqCst)).is_some());
        home.servers.is_dead.store(false, Ordering::SeqCst);
        for _ in 0..6 {
            home.servers.say("DELETE", plain(409, "{}"));
            home.wait(2 * DAY);
            worker.look().await;
        }
        assert_eq!(worker.describe().left_behind.len(), 1);
        assert!(!worker.describe().cleaning_up);
    });
}

#[test]
fn writes_only_private_addresses_and_says_so_before() {
    block_on(async {
        for (address, shown) in [
            ("192.168.1.20", true),
            ("10.1.2.3", true),
            ("fd12::1", true),
            ("203.0.113.9", false),
            ("100.64.0.1", false),
            ("169.254.1.1", false),
            ("2001:db8::1", false),
            ("fe80::1", false),
        ] {
            let home = Home::new();
            let mut parts = home.parts();
            parts.address = address.parse().unwrap();
            let mut worker = Worker::open(parts, home.world());
            let before = worker.describe().address;
            assert_eq!(before.as_deref(), shown.then_some(address));
            worker.set(with_record(&home)).unwrap();
            worker.look().await;
            let view = worker.describe();
            assert_eq!(view.state, "active");
            assert_eq!(addresses(&home).len(), usize::from(shown), "{address}");
            let problem = view.address_problem.map(|problem| problem.code);
            assert_eq!(problem, (!shown).then_some("no_private_address"));
        }
    });
}

#[test]
fn a_record_that_the_owner_changed_is_his() {
    block_on(async {
        let home = Home::new();
        let mut worker = with_address(&home).await;
        // He deleted ours and made the same again, so it has another number.
        home.servers.lock().records[0].id = "theirs".into();
        worker.remove().unwrap();
        worker.look().await;
        assert_eq!(addresses(&home).len(), 1);
        assert!(!worker.describe().cleaning_up);
        // What is in the way is shown.
        home.servers.lock().records[0].content = "203.0.113.9".into();
        worker.set(with_record(&home)).unwrap();
        worker.look().await;
        let conflict = worker.describe().conflict.unwrap();
        assert_eq!(
            (conflict.kind, conflict.value.as_str()),
            ("A", "203.0.113.9")
        );
        assert_eq!(addresses(&home).len(), 1);
    });
}

#[test]
fn checks_what_the_owner_enters() {
    let home = Home::new();
    let mut worker = home.worker();
    type Change = fn(&mut Request);
    let cases: [(Change, &str); 15] = [
        (|r| r.agree_terms = false, "terms_not_agreed"),
        (|r| r.name = "cassist".into(), "name_invalid"),
        (|r| r.name = "192.168.1.20".into(), "name_invalid"),
        (|r| r.name = "*.example.com".into(), "name_invalid"),
        (|r| r.name = "a b.example.com".into(), "name_invalid"),
        (
            |r| r.name = format!("{}example.com", "a.".repeat(120)),
            "name_invalid",
        ),
        (|r| r.provider = None, "provider_unknown"),
        (|r| r.provider = Some("nobody".into()), "provider_unknown"),
        (|r| r.settings.clear(), "field_missing"),
        (
            |r| {
                drop(
                    r.settings
                        .insert("token".into(), Hidden::from("a\r\nb".to_owned())),
                )
            },
            "field_invalid",
        ),
        (
            |r| {
                drop(
                    r.settings
                        .insert("other".into(), Hidden::from("x".to_owned())),
                )
            },
            "field_unknown",
        ),
        (
            |r| r.directory = Some("http://acme.example/".into()),
            "directory_invalid",
        ),
        (|r| r.root = Some("nonsense".into()), "root_invalid"),
        (|r| r.root = Some(" ".repeat(5000) + "x"), "root_invalid"),
        (
            |r| {
                r.customer = Some(Customer {
                    id: String::new(),
                    secret: Hidden::default(),
                })
            },
            "customer_invalid",
        ),
    ];
    for (change, code) in cases {
        let mut request = home.request();
        change(&mut request);
        let refused = worker.set(request).unwrap_err();
        assert_eq!(refused.code, code);
        assert!(!refused.message.contains("cannot do this now"), "{code}");
        assert!(!home.folder.0.join("web.json").exists());
    }
    let mut request = home.request();
    request.name = " B\u{fc}cher.Example.com. ".into();
    worker.set(request).unwrap();
    assert_eq!(
        worker.describe().name.as_deref(),
        Some("xn--bcher-kva.example.com")
    );
    // A secret that is left out stays, for this provider.
    let without_token = |name: &str| {
        let mut request = home.request();
        request.settings.clear();
        request.name = name.into();
        request
    };
    let name = "xn--bcher-kva.example.com";
    worker.set(without_token(name)).unwrap();
    assert!(home.file().contains(TOKEN));
    // Not for another name or authority, also if that is of the same owner.
    let mut elsewhere = without_token(name);
    elsewhere.directory = Some(AUTHORITIES[1].url.into());
    for request in [without_token("www.example.com"), elsewhere] {
        assert_eq!(worker.set(request).unwrap_err().code, "field_missing");
        assert_eq!(worker.describe().name.as_deref(), Some(name));
    }
    assert!(!format!("{:?}", home.request().settings).contains(TOKEN));
}

/// Or whoever may change the settings could have the old token sent to his own server.
#[test]
fn a_secret_that_is_left_out_never_goes_to_another_server() {
    const FIELDS: [Field; 2] = [field("server", "text"), field("token", "secret")];
    const fn field(key: &'static str, kind: &'static str) -> Field {
        Field {
            key,
            kind,
            label: "",
            help: "",
            required: true,
            max_bytes: 64,
        }
    }
    let kind = Provider {
        id: "synthetic",
        name: "",
        warning: "",
        fields: &FIELDS,
        make: |_, _, _| unreachable!(),
    };
    let values = |pairs: &[(&str, &str)]| -> store::Values {
        let pairs = pairs.iter();
        pairs
            .map(|(key, value)| ((*key).to_owned(), Hidden::from((*value).to_owned())))
            .collect()
    };
    let before = values(&[("server", "one.example"), ("token", TOKEN)]);
    let same = values(&[("server", "one.example")]);
    assert!(chosen(&kind, same, Some(&before)) == Ok(before.clone()));
    for changed in [&[("server", "two.example")][..], &[]] {
        let refused = chosen(&kind, values(changed), Some(&before)).unwrap_err();
        assert_eq!(refused.code, "field_missing");
    }
    let long = "x".repeat(5000);
    let refused = chosen(&kind, values(&[("server", &long)]), None).unwrap_err();
    assert_eq!(refused.field, Some("settings"));
    let both = values(&[("server", "two.example"), ("token", "new")]);
    assert!(chosen(&kind, both.clone(), Some(&before)) == Ok(both));
}

#[test]
fn a_file_that_nobody_can_read_is_kept_and_told() {
    let home = Home::new();
    let path = home.folder.0.join("web.json");
    for content in ["{", "{}", r#"{"version":2}"#] {
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut worker = home.worker();
        assert_eq!(
            (state(&worker), code(&worker)),
            ("failed", Some("settings_lost"))
        );
        block_on(worker.look());
        assert_eq!(home.file(), content);
        // Neither does "try again" destroy it.
        assert_eq!(worker.retry().unwrap_err().code, "settings_lost");
        assert_eq!(home.file(), content);
    }
    let mut worker = home.worker();
    worker.set(home.request()).unwrap();
    assert_eq!(state(&worker), "working");
}

/// What a look leaves to do must lie ahead, or the thread would wake every second.
fn assert_sleeps(home: &Home, worker: &Worker, what: &str) {
    let now = home.clock.load(Ordering::SeqCst);
    let next = worker.next(now).unwrap_or(u64::MAX);
    assert!(next > now + 30, "{what}: {next} at {now}");
}

#[test]
fn never_wakes_up_for_something_that_may_not_be_done() {
    block_on(async {
        // The removal of the proof is told to wait, longer than the next try.
        let home = Home::new();
        let mut worker = home.worker();
        worker.set(home.request()).unwrap();
        home.servers.lock().dns_lags = usize::MAX;
        home.servers
            .say("DELETE", problem(429, "", "Retry-After: 7200\r\n"));
        worker.look().await;
        assert_eq!(code(&worker), Some("dns_slow"));
        for _ in 0..12 {
            assert_sleeps(&home, &worker, "blocked");
            let next = worker.describe().next_try.unwrap() / 1000;
            assert!(next > home.clock.load(Ordering::SeqCst));
            home.wait(5 * MINUTE);
            worker.look().await;
        }
        assert_eq!(home.servers.count("DELETE"), 1);

        // Also for a renewal that is due just then.
        let home = Home::new();
        let mut worker = home.ready().await;
        home.wait(70 * DAY);
        worker.stored.provider_blocked = home.clock.load(Ordering::SeqCst) + HOUR;
        worker.look().await;
        assert_sleeps(&home, &worker, "renewal");
        home.wait(HOUR);
        worker.look().await;
        assert_eq!(home.servers.lock().orders.len(), 2);

        // And for an address that may not be written any more.
        let home = Home::new();
        let mut worker = with_address(&home).await;
        worker.address = "192.168.1.33".parse().unwrap();
        home.servers.say("GET /cf/zones", plain(500, ""));
        worker.look().await;
        assert!(worker.describe().address_problem.is_some());
        worker.address = "169.254.7.7".parse().unwrap();
        for _ in 0..3 {
            home.wait(DAY);
            worker.look().await;
            assert_sleeps(&home, &worker, "address");
        }
        // The old one may belong to another device by now.
        assert!(addresses(&home).is_empty());
    });
}

#[test]
fn knows_its_own_records_and_only_those() {
    block_on(async {
        // One that had to stay, and then the name is set up again.
        for moved in [false, true] {
            let home = Home::new();
            let mut worker = with_address(&home).await;
            worker.remove().unwrap();
            home.servers.say("GET /cf/zones", problem(403, "", ""));
            worker.look().await;
            assert_eq!(worker.describe().left_behind.len(), 1);
            if moved {
                worker.address = "192.168.1.33".parse().unwrap();
            }
            worker.set(with_record(&home)).unwrap();
            worker.look().await;
            worker.look().await;
            let view = worker.describe();
            assert_eq!(view.address_problem, None);
            assert!(view.left_behind.is_empty() && view.conflict.is_none());
            assert_eq!(addresses(&home), [("A".into(), view.address.unwrap())]);
            worker.remove().unwrap();
            worker.look().await;
            assert!(addresses(&home).is_empty());
        }

        // The provider refused ours, and the owner makes it himself.
        let home = Home::new();
        let mut worker = home.worker();
        worker.set(with_record(&home)).unwrap();
        home.servers.lock().refuses_addresses = true;
        worker.look().await;
        let problem = worker.describe().address_problem.unwrap();
        assert_eq!(problem.code, "token_refused");
        home.servers.lock().refuses_addresses = false;
        home.servers.lock().records.push(servers::Entry {
            id: "theirs".into(),
            name: NAME.into(),
            kind: "A".into(),
            content: "192.168.1.20".into(),
        });
        for _ in 0..3 {
            home.wait(2 * DAY);
            worker.look().await;
        }
        assert_eq!(worker.describe().address_problem, None);
        worker.remove().unwrap();
        worker.look().await;
        assert_eq!(addresses(&home).len(), 1, "it is his");
    });
}

#[test]
fn trying_again_repairs_a_record_that_somebody_deleted() {
    block_on(async {
        let home = Home::new();
        let mut worker = with_address(&home).await;
        home.servers.lock().records.clear();
        worker.look().await;
        assert!(addresses(&home).is_empty(), "nobody looks all the time");
        worker.retry().unwrap();
        worker.look().await;
        assert_eq!(addresses(&home).len(), 1);
        worker.remove().unwrap();
        worker.look().await;
        assert!(addresses(&home).is_empty());
    });
}

/// By counting, because time says little on a busy computer.
#[test]
fn does_nothing_when_there_is_nothing_to_do() {
    block_on(async {
        let home = Home::new();
        let mut worker = home.worker();
        worker.look().await;
        assert!(worker.has_nothing_to_do());
        assert!(!home.folder.0.join("web.json").exists());

        // With a certificate: one question and one write in six hours.
        let mut worker = home.ready().await;
        worker.look().await;
        assert!(!worker.has_nothing_to_do());
        let written = |home: &Home| fs::metadata(home.folder.0.join("web.json")).unwrap().ino();
        let (mut writes, mut last) = (0, written(&home));
        let asked = home.servers.count("");
        for _ in 0..24 {
            home.wait(HOUR);
            worker.look().await;
            writes += usize::from(std::mem::replace(&mut last, written(&home)) != last);
        }
        assert_eq!(writes, 0, "writes a day");
        // The directory, and the question itself.
        let asked = home.servers.count("") - asked;
        assert!(asked <= 8, "{asked} requests a day");
    });
}

/// The same with its own thread, as the engine uses it.
#[test]
fn runs_beside_everything_else_and_ends_at_once() {
    let home = Home::new();
    let acme = Acme::start_in(home.parts(), home.world()).unwrap();
    block_on(async {
        assert_eq!(acme.view().state, "self_made");
        let mut bad = home.request();
        bad.agree_terms = false;
        assert!(acme.set(bad).await.is_err());
        // A change in the middle of an attempt.
        for _ in 0..3 {
            assert_eq!(acme.set(home.request()).await.unwrap().state, "working");
        }
        while acme.view().state != "active" {
            sleep(Duration::from_millis(5)).await;
        }
        assert!(acme.retry().await.is_ok());
        assert_eq!(acme.remove().await.unwrap().state, "self_made");
        assert_eq!(home.web.name(), None);
    });
    let began = std::time::Instant::now();
    drop(acme);
    assert!(began.elapsed() < STOP_WAIT);
}
