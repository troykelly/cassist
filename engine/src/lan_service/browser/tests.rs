use super::*;
use crate::lan_service::pairing::tests::{exchange, pair, settled, upgrade_request, Fixture};
use crate::lan_service::LocalService;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};

struct Page<'a> {
    service: &'a LocalService,
    host: String,
}

impl<'a> Page<'a> {
    fn new(service: &'a LocalService) -> Self {
        let host = service.local_addr().to_string();
        Self { service, host }
    }

    fn code(&self, right: Permission) -> String {
        let made = self.service.issue_browser_code(right, false);
        made.unwrap_or_else(|error| panic!("{error:?}"))
            .code
            .to_string()
    }

    /// `lines` are more headers, each with its line end.
    fn send(&self, path: &str, lines: &str, body: &str) -> String {
        let host = &self.host;
        let from = format!("Host: {host}\r\nOrigin: https://{host}\r\n");
        self.raw("POST", path, &format!("{from}{lines}"), body)
    }

    fn raw(&self, method: &str, path: &str, lines: &str, body: &str) -> String {
        let length = body.len();
        exchange(
            self.service,
            &format!("{method} {path} HTTP/1.1\r\n{lines}Content-Length: {length}\r\n\r\n{body}"),
        )
    }

    fn pair(&self, code: &str, nonce: u8, lines: &str) -> String {
        self.send("/v1/browser/pair", lines, &entry(code, nonce))
    }

    fn session(&self, lines: &str) -> Value {
        let answer = self.send("/v1/browser/session", lines, "{}");
        assert_eq!(status(&answer), 200, "{answer}");
        body(&answer)
    }
}

fn entry(code: &str, nonce: u8) -> String {
    let nonce = URL_SAFE_NO_PAD.encode([nonce; 32]);
    json!({"code": code, "retryNonce": nonce, "name": "Synthetic browser"}).to_string()
}

fn status(answer: &str) -> u16 {
    answer.split(' ').nth(1).unwrap().parse().unwrap()
}

fn body(answer: &str) -> Value {
    serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
}

/// The value of the cookie, after a look at its attributes.
fn cookie(answer: &str) -> String {
    let mut lines = answer
        .lines()
        .filter_map(|l| l.strip_prefix("Set-Cookie: "));
    let line = lines.next().unwrap();
    assert!(lines.next().is_none());
    let (value, rest) = line.strip_prefix("__Host-cassist=").unwrap().split_at(43);
    assert_eq!(
        rest,
        "; Max-Age=7776000; Path=/; Secure; HttpOnly; SameSite=Strict"
    );
    value.to_owned()
}

fn with(cookie: &str) -> String {
    format!("Cookie: other=1; __Host-cassist={cookie}; __Host-cassist-x=2\r\n")
}

#[test]
fn a_browser_pairs_and_stays_paired_after_a_restart() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    assert_eq!(page.session(""), json!({"paired": false}));
    let code = page.code(Permission::Setup);
    let answer = page.pair(&code, 1, "");
    assert_eq!(status(&answer), 200, "{answer}");
    assert_eq!(body(&answer), json!({"paired": true, "right": "setup"}));
    assert!(service.access().unwrap().living.is_none());
    assert!(answer.contains("\r\nCache-Control: no-store\r\n"));
    let value = cookie(&answer);
    assert_eq!(cookie(&page.pair(&code, 1, "")), value, "a lost answer");

    let list = service.paired_controllers().unwrap();
    let [entry] = &list[..] else {
        panic!("one pairing")
    };
    assert_eq!(entry.name, "Synthetic browser");
    let at = format!("https://{}", page.host);
    assert!(entry.made_for.kind == Kind::Browser { at });
    service.shutdown().unwrap();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let answer = page.send("/v1/browser/session", &with(&value), "");
    assert_eq!(body(&answer), json!({"paired": true, "right": "setup"}));
    assert_eq!(cookie(&answer), value, "it is only set again");

    // Removed, it is gone at once, also for a lost answer.
    let code = page.code(Permission::Read);
    let second = cookie(&page.pair(&code, 2, ""));
    let id = service.paired_controllers().unwrap()[0].grant_id;
    assert!(service.revoke_grant(id).unwrap());
    // The same if somebody else removed it, and that is not saved yet.
    let leaving = json!({"paired": false, "leaving": true});
    assert_eq!(page.session(&with(&second)), leaving);
    assert_eq!(status(&page.pair(&code, 2, "")), 403);
}

/// Whether to go on to such an address is for the browser and its owner. The engine refuses
/// nothing for the dates.
#[test]
fn a_browser_pairs_and_stays_with_a_certificate_that_has_ended() {
    let fixture = Fixture::dated(true);
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let answer = page.pair(&page.code(Permission::Control), 1, "");
    assert_eq!(status(&answer), 200, "{answer}");
    let value = cookie(&answer);
    let paired = json!({"paired": true, "right": "control"});
    assert_eq!(page.session(&with(&value)), paired);
    settled(&service);
    service.shutdown().unwrap();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    assert_eq!(page.session(&with(&value)), paired);
    let left = page.send("/v1/browser/leave", &with(&value), "");
    assert_eq!(body(&left)["changed"], true, "{left}");
}

/// The owner has gone back from a version that can give a device only some outputs. The device
/// is told to come back later, and never to forget its pairing.
#[test]
fn a_device_with_an_unknown_limit_hears_exactly_what_the_text_says() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let browser = cookie(&page.pair(&page.code(Permission::Setup), 1, ""));
    let acl = crate::lan::AccessList::for_local_player();
    let grant = service.issue_grant(Permission::Control, acl).unwrap();
    let token = pair(&service, &grant);
    settled(&service);
    service.shutdown().unwrap();
    crate::lan::limit_all_stored(&fixture.path);

    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let shared: Value = serde_json::from_str(include_str!(
        "../../../../api/app-wire/no-access-now.example.json"
    ))
    .unwrap();
    let ask = |token: &str| exchange(&service, &upgrade_request(&service, token));
    assert_eq!(ask(&token), shared["response"].as_str().unwrap());
    // Only whoever holds the token hears that.
    assert_eq!(status(&ask(&"A".repeat(43))), 401);

    let answer = page.send("/v1/browser/session", &with(&browser), "");
    assert_eq!(status(&answer), 503, "{answer}");
    assert!(answer.contains("\r\nRetry-After: 60\r\n"), "{answer}");
    assert!(!answer.contains("Set-Cookie"));
    let answer = body(&answer);
    assert_eq!(answer["type"], "/problems/no_access_now");
    assert_eq!(answer["noAccess"], "limit_unknown");
    assert_eq!(answer["error"]["code"], "no_access_now");
    assert_eq!(answer["error"]["retryAfterMs"], 60_000);

    // It can still leave.
    let left = page.send("/v1/browser/leave", &with(&browser), "");
    assert_eq!(body(&left)["changed"], true, "{left}");
    assert_eq!(page.session(&with(&browser))["paired"], false);
}

#[test]
fn only_our_own_page_at_our_own_address_is_heard() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let code = page.code(Permission::Control);
    let host = page.host.clone();
    let port = service.local_addr().port();
    let good = format!("Host: {host}\r\n");
    let own = format!("Origin: https://{host}\r\n");
    let origins = [
        String::new(),
        "Origin: null\r\n".into(),
        "Origin: \r\n".into(),
        format!("Origin: http://{host}\r\n"),
        "Origin: https://127.0.0.1\r\n".into(),
        "Origin: https://127.0.0.1:1\r\n".into(),
        format!("Origin: https://localhost:{port}\r\n"),
        format!("Origin: HTTPS://{host}\r\n"),
        format!("Origin: https://{host}/\r\n"),
        format!("{own}{own}"),
        "Sec-Fetch-Site: same-origin\r\n".into(),
    ];
    let hosts = [
        String::new(),
        format!("Host: localhost:{port}\r\n"),
        "Host: 127.0.0.1\r\n".into(),
        "Host: \r\n".into(),
        format!("{good}{good}"),
    ];
    let lines = origins
        .iter()
        .map(|origin| format!("{good}{origin}"))
        .chain(hosts.iter().map(|host| format!("{host}{own}")));
    for lines in lines {
        for path in ["pair", "session", "nothing"] {
            let path = format!("/v1/browser/{path}");
            let answer = page.raw("POST", &path, &lines, &entry(&code, 1));
            assert_eq!(status(&answer), 403, "{lines}");
            assert_eq!(body(&answer)["error"]["code"], "forbidden");
            assert!(!answer.contains("Set-Cookie"));
            assert!(!answer.contains("Access-Control"));
        }
    }
    // Nor a question of a browser whether it may.
    let from = format!("{good}{own}");
    let answer = page.raw("OPTIONS", "/v1/browser/pair", &from, "");
    assert_eq!(status(&answer), 403);
    for (method, path) in [
        ("GET", "/v1/browser/session"),
        ("POST", "/v1/browser/pair?code=1"),
        ("POST", "/v1/browser/"),
    ] {
        assert_eq!(status(&page.raw(method, path, &from, "")), 404);
    }
    // None of them used up the code.
    assert_eq!(status(&page.pair(&code, 1, "")), 200);
}

#[test]
fn every_wrong_code_has_the_same_answer() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let replaced = page.code(Permission::Control);
    let used = page.code(Permission::Control);
    assert_eq!(status(&page.pair(&used, 1, "")), 200);
    let good = page.code(Permission::Control);
    let mut answers: Vec<_> = [&*replaced, &used, "", "2222-2222", "x", "<script>"]
        .iter()
        .map(|code| page.pair(code, 2, ""))
        .collect();
    assert_eq!(status(&answers[0]), 403);
    assert_eq!(body(&answers[0])["error"]["code"], "code_not_valid");
    answers.dedup();
    assert_eq!(answers.len(), 1);
    // Wrong in themselves, which no typing mistake can cause.
    let nonce = URL_SAFE_NO_PAD.encode([1; 32]);
    for wrong in [
        json!({"code": good}),
        json!({"code": good, "retryNonce": "x"}),
        json!({"code": 1, "retryNonce": nonce}),
        json!({"code": good, "retryNonce": nonce, "right": "setup"}),
        json!([good, nonce, null]),
    ] {
        let answer = page.send("/v1/browser/pair", "", &wrong.to_string());
        assert_eq!(status(&answer), 400, "{wrong}");
        assert!(!answer.contains(&*good));
    }
    let mut codes = (0..40).map(|_| status(&page.pair("2222-2222", 1, "")));
    assert!(codes.any(|status| status == 429));
}

#[test]
fn a_cookie_is_no_bearer_and_a_bearer_is_no_cookie() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let value = cookie(&page.pair(&page.code(Permission::Setup), 1, ""));
    let host = &page.host;
    let bearer = format!("Authorization: Bearer {value}\r\n");
    let get = |lines: &str| {
        let head = format!("GET /v1/capabilities HTTP/1.1\r\nHost: {host}\r\n{lines}\r\n");
        status(&exchange(&service, &head))
    };
    assert_eq!(get(&bearer), 401);
    // The way in for apps still refuses all that comes from a browser.
    assert_eq!(get(&with(&value)), 400);
    assert_eq!(get(&format!("Origin: https://{host}\r\n")), 400);
    let both = format!("{}{bearer}", with(&value));
    let refused = |lines: &str| status(&page.send("/v1/browser/session", lines, "{}"));
    assert_eq!(refused(&both), 400);
    assert_eq!(refused(&format!("{}{}", with(&value), with(&value))), 400);
    let twice = format!("Cookie: __Host-cassist={value}; __Host-cassist={value}\r\n");
    assert_eq!(refused(&twice), 400);
    for other in ["cassist", "__host-cassist", "__Host-cassist-x"] {
        let lines = format!("Cookie: {other}={value}\r\n");
        assert_eq!(page.session(&lines), json!({"paired": false}));
    }

    let grant = service.issue_grant(
        Permission::Setup,
        crate::lan::AccessList::for_local_player(),
    );
    let envelope: Value = serde_json::from_slice(&grant.unwrap().envelope).unwrap();
    let nonce = URL_SAFE_NO_PAD.encode([1; 32]);
    let request = json!({"grant": envelope["grant"], "retryNonce": nonce}).to_string();
    let lines = format!("Host: {host}\r\nContent-Type: application/json\r\n");
    let answer = page.raw("POST", "/v1/pairing", &lines, &request);
    let paired = body(&answer);
    assert_eq!(
        (&paired["permission"], &paired["right"]),
        (&json!("control"), &json!("setup"))
    );
    let token = paired["accessToken"].as_str().unwrap().to_owned();
    assert_eq!(page.session(&with(&token)), json!({"paired": false}));
    assert_eq!(get(&format!("Authorization: Bearer {token}\r\n")), 200);
}

#[test]
fn a_browser_that_pairs_again_replaces_itself() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let first = cookie(&page.pair(&page.code(Permission::Control), 1, ""));
    let less = page.code(Permission::Read);
    let answer = page.pair(&less, 1, &with(&first));
    assert_eq!(status(&answer), 409);
    assert_eq!(body(&answer)["error"]["code"], "right_would_shrink");
    assert_eq!(service.pairing_health().unwrap().failed_pairing, None);
    let second = cookie(&page.pair(&page.code(Permission::Setup), 1, &with(&first)));
    assert_ne!(first, second);
    assert_eq!(page.session(&with(&first)), json!({"paired": false}));
    assert_eq!(page.session(&with(&second))["right"], "setup");
    assert_eq!(service.paired_controllers().unwrap().len(), 1);
}

#[test]
fn many_foreign_cookies_fit_and_odd_heads_are_refused() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let value = cookie(&page.pair(&page.code(Permission::Read), 1, ""));
    let foreign = format!("a={}; ", "b".repeat(12 * 1024));
    let lines = format!("Cookie: {foreign}__Host-cassist={value}\r\n");
    assert_eq!(page.session(&lines)["paired"], true);
    let too_many = format!("Cookie: a={}\r\n", "b".repeat(16 * 1024));
    let answer = page.send("/v1/browser/session", &too_many, "{}");
    assert_eq!(status(&answer), 413);

    let host = &page.host;
    let from = format!("Host: {host}\r\nOrigin: https://{host}\r\n");
    for (lines, body, expected) in [
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 2\r\n",
            "{}",
            400,
        ),
        ("Upgrade: websocket\r\nContent-Length: 2\r\n", "{}", 400),
        ("Expect: 100-continue\r\nContent-Length: 2\r\n", "{}", 400),
        ("Content-Length: 2\r\nContent-Length: 2\r\n", "{}", 400),
        ("Content-Length: +2\r\n", "{}", 400),
        ("", "", 400),
        // A second request behind the first one.
        ("Content-Length: 2\r\n", "{}POST /", 400),
        ("Content-Length: 4097\r\n", "", 413),
        ("Content-Length: 2\r\n", "[]", 400),
        ("X: 1\nContent-Length: 2\r\n", "{}", 400),
    ] {
        let request = format!("POST /v1/browser/session HTTP/1.1\r\n{from}{lines}\r\n{body}");
        let answer = exchange(&service, &request);
        assert_eq!(status(&answer), expected, "{lines}");
        assert!(answer.contains("Connection: close\r\n"));
    }
    let old = format!("POST /v1/browser/session HTTP/1.0\r\n{from}Content-Length: 2\r\n\r\n{{}}");
    assert_eq!(status(&exchange(&service, &old)), 400);
}

#[test]
fn a_path_is_known_from_its_first_bytes() {
    for (bytes, expected) in [
        ("", None),
        ("POST", None),
        ("POST /v1/brow", None),
        ("POST /v1/browser/", Some(true)),
        ("GET /v1/browser/x HTTP", Some(true)),
        ("POST /v1/pairing", Some(false)),
        ("POST /v1/app", Some(false)),
        ("AVERYLONGMETHODNAME", Some(false)),
    ] {
        assert_eq!(is_for_browser(bytes.as_bytes()), expected, "{bytes}");
    }
}

#[test]
fn a_full_list_is_said_as_it_is() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    for number in 0..crate::lan::MAX_PAIRINGS {
        let grant =
            service.issue_grant(Permission::Read, crate::lan::AccessList::for_local_player());
        let envelope: Value = serde_json::from_slice(&grant.unwrap().envelope).unwrap();
        let nonce = URL_SAFE_NO_PAD.encode([1; 32]);
        let request = json!({"grant": envelope["grant"], "retryNonce": nonce}).to_string();
        let lines = format!("Host: {}\r\nContent-Type: application/json\r\n", page.host);
        let answer = page.raw("POST", "/v1/pairing", &lines, &request);
        assert_eq!(status(&answer), 201, "{number}");
        // Its place at the disk is free only a moment after the answer.
        settled(&service);
    }
    let code = page.code(Permission::Control);
    // Nobody learns that without a code.
    let answer = page.pair("2222-2222", 1, "");
    assert_eq!(body(&answer)["error"]["code"], "code_not_valid");
    let answer = page.pair(&code, 1, "");
    assert_eq!(status(&answer), 409);
    assert_eq!(body(&answer)["error"]["code"], "no_place");
    // Then the same code works.
    let id = service.paired_controllers().unwrap()[0].grant_id;
    assert!(service.revoke_grant(id).unwrap());
    assert_eq!(status(&page.pair(&code, 1, "")), 200);
}

/// The head can arrive in any two parts, also in the middle of its end.
#[test]
fn a_head_that_comes_in_two_parts_is_understood() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let host = Page::new(&service).host;
    let request = format!(
        "POST /v1/browser/session HTTP/1.1\r\nHost: {host}\r\nOrigin: https://{host}\r\n\
         Content-Length: 2\r\n\r\n{{}}"
    );
    let end = request.find("\r\n\r\n").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for part in [1, 5, 18, end, end + 1, end + 2, end + 3, end + 4, end + 5] {
        let answer = runtime.block_on(async {
            let (mut client, mut server) = tokio::io::duplex(4 * 1024);
            let talk = async {
                client.write_all(&request.as_bytes()[..part]).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                client.write_all(&request.as_bytes()[part..]).await.unwrap();
                let mut answer = String::new();
                client.read_to_string(&mut answer).await.unwrap();
                answer
            };
            let serve = async {
                crate::lan_service::http::serve(&mut server, &service.state)
                    .await
                    .unwrap();
                drop(server);
            };
            let limit = std::time::Duration::from_secs(20);
            let both = async { tokio::join!(talk, serve).0 };
            tokio::time::timeout(limit, both).await.unwrap()
        });
        assert_eq!(status(&answer), 200, "{part}");
    }
}

/// The owner changes the port. The browser keeps its pairing, but `Origin` must follow.
#[test]
fn a_browser_stays_paired_after_a_start_on_another_port() {
    let mut fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let code = page.code(Permission::Setup);
    let value = cookie(&page.pair(&code, 1, ""));
    let before = page.host.clone();
    service.shutdown().unwrap();

    fixture.listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    assert_ne!(page.host, before);
    let session = page.session(&with(&value));
    assert_eq!(session, json!({"paired": true, "right": "setup"}));
    let host = &page.host;
    for lines in [
        format!("Host: {host}\r\nOrigin: https://{before}\r\n"),
        format!("Host: {before}\r\nOrigin: https://{before}\r\n"),
    ] {
        let lines = format!("{lines}{}", with(&value));
        let answer = page.raw("POST", "/v1/browser/session", &lines, "{}");
        assert_eq!(status(&answer), 403);
    }
}

/// Tries from the network are not counted as those of this computer.
#[test]
fn a_connection_that_is_not_from_here_uses_up_only_the_tries_of_the_network() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    // A connection in memory counts as one from the network.
    let full = |_: &u32| status(&page.pair("2222-2222", 1, "")) == 429;
    assert!((0..200).find(full).is_some());
    let mut authority = service.state.authority().unwrap();
    let now = ClockSample::now().unwrap();
    assert!(authority
        .try_browser_code(now, Typist::Here, "2222-2222")
        .is_ok());
}

/// The answer to a good code was lost, and the browser has no tries left in this second.
#[test]
fn a_lost_answer_is_given_again_before_the_limit_of_tries() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let code = page.code(Permission::Control);
    let first = page.pair(&code, 1, "");
    assert_eq!(status(&first), 200);
    let full = |nonce: u8, code: &str| {
        // All in one second, however slow this computer is.
        (0..200).any(|_| status(&page.pair("2222-2222", 9, "")) == 429)
            && status(&page.pair(code, nonce, "")) == 429
    };
    // Somebody else with the right code learns nothing, not even that it was used.
    assert!((0..50).any(|_| full(2, &code)));
    // Nor does the browser itself with a wrong one.
    assert!((0..50).any(|_| full(1, "3333-3333")));
    for _ in 0..40 {
        let again = page.pair(&code, 1, "");
        assert_eq!(status(&again), 200, "{again}");
        assert_eq!(cookie(&again), cookie(&first));
    }
    assert_eq!(service.paired_controllers().unwrap().len(), 1);
}

/// The access ends at once. The cookie stays until that is saved: it opens nothing, but only
/// it tells who asks again.
#[test]
fn a_browser_leaves_at_once_and_forgets_its_cookie_once_that_is_saved() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let forgets = "\r\nSet-Cookie: __Host-cassist=; Max-Age=0; Path=/; Secure; HttpOnly; \
                   SameSite=Strict\r\n";
    let leave = |lines: &str| {
        let answer = page.send("/v1/browser/leave", lines, "{}");
        assert_eq!(status(&answer), 200, "{answer}");
        let said = body(&answer);
        let is_saved = said["saved"] == "saved";
        assert_eq!(answer.contains(forgets), is_saved, "{answer}");
        assert_eq!(answer.contains("Set-Cookie"), is_saved, "{answer}");
        said
    };
    let left = |changed: bool, saved: &str| json!({"changed": changed, "saved": saved});
    let leaving = json!({"paired": false, "leaving": true});
    let removed = || service.all_controllers().unwrap().0.len();
    let value = cookie(&page.pair(&page.code(Permission::Control), 1, ""));
    settled(&service);
    // Nobody has said how to look whether a restart finds the save, so it is not promised,
    // however often it is asked.
    assert_eq!(leave(&with(&value)), left(true, "not_on_disk"));
    assert_eq!(leave(&with(&value)), left(false, "not_on_disk"));
    assert_eq!(page.session(&with(&value)), leaving);
    assert!(service.paired_controllers().unwrap().is_empty());
    assert_eq!(removed(), 1);

    let path = fixture.path.clone();
    service.reopens_with(move || std::fs::File::open(&path).map(Into::into));
    assert_eq!(leave(&with(&value)), left(false, "saved"));
    assert_eq!(page.session(&with(&value)), json!({"paired": false}));
    let value = cookie(&page.pair(&page.code(Permission::Control), 1, ""));
    settled(&service);
    // The disk refuses. It has no access all the same, and asking again saves again.
    let blocker = fixture.path.join("controllers.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    assert_eq!(leave(&with(&value)), left(true, "not_on_disk"));
    assert_eq!(page.session(&with(&value)), leaving);
    assert_eq!(removed(), 1);
    std::fs::remove_dir(&blocker).unwrap();
    assert_eq!(leave(&with(&value)), left(false, "saved"));
    assert_eq!(removed(), 0);
    // Nobody at all leaves without harm, and an unknown cookie goes.
    assert_eq!(leave(&with(&value)), left(false, "saved"));
    assert_eq!(leave(""), left(false, "saved"));
    let more = page.send("/v1/browser/leave", "", r#"{"id":"x"}"#);
    assert_eq!(body(&more)["error"]["code"], "unknown_field");
    assert_eq!(body(&more)["error"]["field"], "id");
}

/// What a browser really does: it keeps the cookie that nobody told it to delete. Nothing
/// that was called saved comes back after a restart.
#[test]
fn a_browser_that_was_told_it_has_left_never_comes_back() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let path = fixture.path.clone();
    service.reopens_with(move || std::fs::File::open(&path).map(Into::into));
    let page = Page::new(&service);
    let value = cookie(&page.pair(&page.code(Permission::Setup), 1, ""));
    settled(&service);
    let blocker = fixture.path.join("controllers.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    for _ in 0..3 {
        let answer = page.send("/v1/browser/leave", &with(&value), "{}");
        assert!(!answer.contains("Set-Cookie"));
        assert_eq!(body(&answer)["saved"], "not_on_disk");
    }
    // The computer stops without another good save.
    assert!(service.shutdown().is_err());
    std::fs::remove_dir(&blocker).unwrap();
    let service = fixture.start().unwrap();
    let path = fixture.path.clone();
    service.reopens_with(move || std::fs::File::open(&path).map(Into::into));
    let page = Page::new(&service);
    assert_eq!(
        page.session(&with(&value))["paired"],
        true,
        "as it was told"
    );
    let answer = page.send("/v1/browser/leave", &with(&value), "{}");
    assert_eq!(body(&answer)["saved"], "saved");
    service.shutdown().unwrap();
    let service = fixture.start().unwrap();
    let after = Page::new(&service).session(&with(&value));
    assert_eq!(after, json!({"paired": false}));
}

/// Saved, but not where a restart looks: that stays so when it is asked again.
#[test]
fn leaving_is_never_called_saved_while_the_folder_is_another_one() {
    let (fixture, other) = (Fixture::new(), Fixture::new());
    let service = fixture.start().unwrap();
    let path = other.path.clone();
    service.reopens_with(move || std::fs::File::open(&path).map(Into::into));
    let page = Page::new(&service);
    let value = cookie(&page.pair(&page.code(Permission::Setup), 1, ""));
    settled(&service);
    for _ in 0..2 {
        let answer = body(&page.send("/v1/browser/leave", &with(&value), "{}"));
        assert_eq!(answer["saved"], "not_on_disk");
        settled(&service);
    }
}

/// The rule for a connection that goes on: only after a valid cookie.
#[tokio::test]
async fn only_a_paired_browser_may_go_on_with_its_connection() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let page = Page::new(&service);
    let host = &page.host;
    let ask = async |path: &str, cookie: &str, body: &str| {
        let length = body.len();
        let head = format!(
            "POST /v1/browser/{path} HTTP/1.1\r\nHost: {host}\r\nOrigin: https://{host}\r\n\
             {cookie}Content-Length: {length}\r\n\r\n"
        );
        let head = Head::parse(head.as_bytes(), &service.state.identity);
        let head = head.unwrap().unwrap();
        head.answer(&service.state, Typist::Network(None), body.as_bytes())
            .await
    };
    let code = page.code(Permission::Control);
    let paired = ask("pair", "", &entry(&code, 1)).await;
    assert!(paired.status.starts_with("200") && !paired.may_stay);
    let value = cookie(&paired.headers);
    assert!(ask("session", &with(&value), "{}").await.may_stay);
    for (path, cookie, body) in [
        ("session", String::new(), "{}"),
        ("session", with(&"A".repeat(43)), "{}"),
        ("session", with(&value), "[]"),
        ("pair", with(&value), "{}"),
        ("leave", with(&value), "{}"),
    ] {
        assert!(!ask(path, &cookie, body).await.may_stay, "{path} {body}");
    }
}

/// The text of the API and this code can not drift apart unnoticed.
mod contract {
    use super::*;

    fn text(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    fn operations() -> Value {
        text(include_str!("../../../../api/router/operations.json"))
    }

    fn examples() -> Value {
        text(include_str!("../../../../api/router/examples.json"))
    }

    #[test]
    fn every_refusal_has_the_status_and_the_sentences_of_the_text() {
        let errors = &operations()["errors"];
        let refusals = [
            (Refusal::Invalid, "invalid_request"),
            (Refusal::UnknownField(None), "unknown_field"),
            (Refusal::Forbidden, "forbidden"),
            (Refusal::CodeNotValid, "code_not_valid"),
            (Refusal::WouldShrink, "right_would_shrink"),
            (Refusal::NoPlace, "no_place"),
            (Refusal::NotSaved, "not_saved"),
            (Refusal::NotFound, "not_found"),
            (Refusal::TooLarge, "too_large"),
            (Refusal::TooMany, "rate_limited"),
            (Refusal::Unavailable, "unavailable"),
        ];
        for (refusal, code) in refusals {
            let answer = Answer::from(refusal);
            let body: Value = serde_json::from_slice(&answer.body).unwrap();
            let said = &errors[code];
            assert_eq!(body["error"]["code"], code);
            assert_eq!(body["status"], said["status"], "{code}");
            assert!(answer.status.starts_with(&said["status"].to_string()));
            assert_eq!(body["error"]["message"], said["message"], "{code}");
            assert_eq!(body["error"]["next"], said["next"], "{code}");
        }
    }

    #[test]
    fn the_examples_of_the_text_mean_here_what_it_says() {
        let fixture = Fixture::new();
        let service = fixture.start().unwrap();
        let page = Page::new(&service);
        let examples = examples();
        let mut seen = 0;
        for name in ["pair", "session", "leave"] {
            let path = format!("/v1/browser/{name}");
            let requests = &examples["browser"][name]["request"];
            for example in requests["valid"].as_array().unwrap() {
                let answer = page.send(&path, "", &example["body"].to_string());
                // Well formed. No code waits, so none can be valid.
                let expected = if name == "pair" { 403 } else { 200 };
                assert_eq!(status(&answer), expected, "{example}");
                if name == "pair" {
                    assert_eq!(body(&answer)["error"]["code"], "code_not_valid");
                }
                seen += 1;
            }
            for example in requests["invalid"].as_array().unwrap() {
                assert_eq!(example["rule"], "schema", "a new kind of example");
                let answer = page.send(&path, "", &example["body"].to_string());
                assert_eq!(status(&answer), 400, "{example}");
                seen += 1;
            }
        }
        assert!(seen >= 8, "{seen}");
    }

    #[test]
    fn the_lengths_of_the_text_are_those_of_the_code() {
        let fixture = Fixture::new();
        let service = fixture.start().unwrap();
        let page = Page::new(&service);
        let fields = &operations()["browser"]["pair"]["request"]["properties"];
        // 42 letters and one of those that leave no bit over, and nothing behind it.
        let pattern = fields["retryNonce"]["pattern"].as_str().unwrap();
        let rest = pattern.strip_prefix("^[A-Za-z0-9_-]{42}[").unwrap();
        let last = rest.strip_suffix(r"](?![\s\S])").unwrap();
        let status_of = |nonce: &str| {
            let request = json!({"code": "2222-2222", "retryNonce": nonce});
            let answer = page.send("/v1/browser/pair", "", &request.to_string());
            status(&answer)
        };
        let start = "A".repeat(42);
        // The authority counts tries, so each of these is only sent once.
        for byte in b' '..=b'~' {
            let end = char::from(byte);
            let taken = Secret::parse(&format!("{start}{end}")).is_ok();
            assert_eq!(taken, last.contains(end), "{end:?}");
        }
        for count in 0..=255 {
            let nonce = URL_SAFE_NO_PAD.encode([count; 32]);
            assert!(nonce.len() == 43 && last.contains(&nonce[42..]));
        }
        assert_eq!(status_of(&format!("{start}A")), 403);
        for wrong in [start.clone(), format!("{start}AA"), format!("{start}B")] {
            assert_eq!(status_of(&wrong), 400, "{wrong}");
        }

        // As much as a client may send, and more: a wrong code, never a wrong request.
        let most = fields["code"]["maxLength"].as_u64().unwrap() as usize;
        for length in [most, most + 1, 1_000] {
            let answer = page.pair(&"2".repeat(length), 1, "");
            assert_eq!(body(&answer)["error"]["code"], "code_not_valid");
        }

        // These stand only in sentences. Once they are fields there, read them.
        assert_eq!(crate::lan::CODE_TRIES_PER_SECOND, 32);
        assert_eq!(crate::lan::CODE_TRIES_PER_ADDRESS, 4);
        assert_eq!(crate::lan::GRANT_SECS, 300);
        let long = Introduction::new(&"n".repeat(500), None);
        assert_eq!(long.name().len(), 128);
    }
}
