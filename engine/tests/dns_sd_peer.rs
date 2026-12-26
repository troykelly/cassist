// SPDX-License-Identifier: Apache-2.0
//! Offers and looks for services, for tests against other programs. See `dns_sd`.
#![cfg(target_os = "linux")]

use cassist_engine::dns_sd::{Card, DnsSd, Pair, Service};
use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

fn service(name: &str, kind: &str, port: u16, txt: &[(&str, &str)]) -> Service {
    let txt = txt.iter().map(|(k, v)| ((*k).into(), (*v).into()));
    Service {
        name: name.into(),
        kind: kind.into(),
        subtypes: Vec::new(),
        port,
        txt: txt.collect(),
    }
}

/// Runs for `CASSIST_DNS_SD_SECONDS`. Only inside a private network.
#[test]
#[ignore = "needs a private network and other programs"]
fn dns_sd_peer() {
    let get = |name: &str| std::env::var(name).unwrap();
    let seconds = get("CASSIST_DNS_SD_SECONDS").parse().unwrap();
    let start = Instant::now();
    let say = |text: String| println!("[{:6.2}] {text}", start.elapsed().as_secs_f32());
    // Cards such as `eth0=192.0.2.1/24,fe80::1/64`, with spaces between them. The file can
    // change while this runs.
    let file = get("CASSIST_DNS_SD_CARDS");
    let cards = || -> Vec<Card> {
        let text = std::fs::read_to_string(&file).unwrap();
        let card = |card: &str| {
            let (name, addresses) = card.split_once('=').unwrap();
            let path = format!("/sys/class/net/{name}/ifindex");
            let index = std::fs::read_to_string(path).unwrap();
            let index = index.trim().parse().unwrap();
            let address = |text: &str| {
                let (ip, length) = text.split_once('/').unwrap();
                (ip.parse().unwrap(), length.parse().unwrap())
            };
            let addresses: Vec<(IpAddr, u8)> = addresses.split(',').map(address).collect();
            let open = |usable: fn(&IpAddr) -> bool| {
                let (ip, _) = addresses.iter().find(|(ip, _)| usable(ip))?;
                Some(Pair::open(name, index, *ip).unwrap())
            };
            let link_local =
                |ip: &IpAddr| matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local());
            let (v4, v6) = (open(IpAddr::is_ipv4), open(link_local));
            Card {
                index,
                addresses,
                v4,
                v6,
            }
        };
        text.split_whitespace().map(card).collect()
    };
    let mut cards_text = std::fs::read_to_string(&file).unwrap();
    let dns = DnsSd::start("cassist-lab").unwrap();
    dns.set_cards(cards()).unwrap();
    let id = "A".repeat(43);
    let cassist = |state| {
        let txt = [("txtvers", "1"), ("id", &id), ("protovers", state)];
        service("Cassist", "_cassist._tcp", 8443, &txt)
    };
    let main = dns.advertise(cassist("1")).unwrap();
    let streams: Vec<_> = [
        ("Küche", 8554, "/by-name/kitchen"),
        ("Studio A", 8555, "/a"),
    ]
    .map(|(name, port, path)| service(name, "_rtsp._tcp", port, &[("path", path)]))
    .map(|s| dns.advertise(s).unwrap())
    .into();
    let browser = dns.browse("_cassist._tcp", None).unwrap();
    let (mut name, mut list) = (None, Vec::new());
    let mut changed = false;
    while start.elapsed() < Duration::from_secs(seconds) {
        let new = std::fs::read_to_string(&file).unwrap();
        if new != cards_text {
            let done = dns.set_cards(cards()).unwrap();
            let _ = done.recv_timeout(Duration::from_secs(1));
            say(format!("cards: {}", new.trim()));
            cards_text = new;
        }
        let new = main.name().borrow().clone();
        if new != name {
            say(format!("our name: {new:?}"));
            name = new;
        }
        let new: Vec<_> = browser.list().to_vec();
        if new != list {
            let show = |f: &cassist_engine::dns_sd::Found| {
                format!(
                    "{}@{} {:?}:{} {:?}",
                    f.name, f.card, f.addresses, f.port, f.txt
                )
            };
            say(format!(
                "found: {:?}",
                new.iter().map(show).collect::<Vec<_>>()
            ));
            list = new;
        }
        if !changed && start.elapsed() > Duration::from_secs(seconds / 2) {
            main.set_txt(cassist("2").txt).unwrap();
            say("details changed".into());
            changed = true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for advert in streams.into_iter().chain([main]) {
        let _ = advert.withdraw().recv_timeout(Duration::from_secs(1));
    }
    say(format!("withdrawn; {:?}", dns.direct_answers()));
}
