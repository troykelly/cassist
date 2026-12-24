// SPDX-License-Identifier: Apache-2.0
//! The same against Pebble, the test server of Let's Encrypt, which shares no code with
//! ours. It looks up the proof in our synthetic DNS. Not part of the normal run:
//!
//! `CASSIST_PEBBLE=/path/to/pebble cargo test -p cassist-engine pebble -- --ignored`

use super::*;
use std::process::{Child, Command, Stdio};

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "needs the program Pebble"]
fn gets_and_renews_certificates_from_pebble() {
    let program = std::env::var_os("CASSIST_PEBBLE").expect("CASSIST_PEBBLE");
    for method in [Method::Dns, Method::Http] {
        let home = Home::new();
        let free = || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let (listen, manage) = (free(), free());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http = listener.local_addr().unwrap();
        home.servers.lock().http = Some(http);
        let _served = PlainHttp::start(
            listener,
            "https://127.0.0.1:8443",
            Arc::clone(&home.web),
            Arc::clone(&home.challenge),
        );
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let path = |name: &str| home.folder.0.join(name);
        fs::write(path("server.pem"), pem("CERTIFICATE", made.cert.der())).unwrap();
        fs::write(
            path("server.key"),
            pem("PRIVATE KEY", &made.signing_key.serialize_der()),
        )
        .unwrap();
        let config = serde_json::json!({"pebble": {
            "listenAddress": listen.to_string(), "managementListenAddress": manage.to_string(),
            "certificate": path("server.pem"), "privateKey": path("server.key"),
            "httpPort": http.port(), "tlsPort": 5001, "ocspResponderURL": "",
            "externalAccountBindingRequired": false,
            "retryAfter": {"authz": 1, "order": 1}, "keyAlgorithm": "ecdsa",
            "profiles": {"default": {"description": "x", "validityPeriod": 7776000}},
        }});
        fs::write(path("pebble.json"), config.to_string()).unwrap();
        // With its normal share of refused numbers, and short pauses.
        let child = Command::new(&program)
            .arg("-config")
            .arg(path("pebble.json"))
            .args(["-dnsserver", &home.servers.dns.to_string()])
            .env("PEBBLE_VA_SLEEPTIME", "1")
            .env("PEBBLE_WFE_NONCEREJECT", "20")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _running = Running(child);
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while std::net::TcpStream::connect(listen).is_err() {
            assert!(std::time::Instant::now() < end, "Pebble does not start");
            std::thread::sleep(Duration::from_millis(50));
        }

        // Its certificates are dated by the real clock.
        let real = (World::real().now)().unwrap();
        home.clock.store(real, Ordering::SeqCst);
        let mut request = home.request();
        request.method = method;
        request.directory = Some(format!("https://{listen}/dir"));
        request.root = Some(pem("CERTIFICATE", made.cert.der()));
        block_on(async {
            let mut world = home.world();
            world.second = Duration::from_millis(300);
            let mut worker = Worker::open(home.parts(), world);
            worker.set(request).unwrap();
            worker.look().await;
            assert_eq!(state(&worker), "active", "{method:?} {:?}", code(&worker));
            assert!(home.servers.lock().records.is_empty());
            // It answers when to renew.
            home.clock.fetch_add(1, Ordering::SeqCst);
            worker.look().await;
            let renewal = worker.stored.certificate.as_ref().unwrap().renewal;
            assert!(renewal.is_some_and(|info| info.start > real));

            // 61 days later, by our clock only.
            let before = leaf(&worker);
            home.clock.fetch_add(61 * DAY, Ordering::SeqCst);
            worker.look().await;
            assert_eq!(state(&worker), "active", "{method:?} {:?}", code(&worker));
            assert_ne!(leaf(&worker), before);
        });
    }
}
