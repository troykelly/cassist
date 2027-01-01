use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

const LINK: Link = Link { card: 1, v6: false };

fn place(card: u32, last: u8) -> Place {
    Place {
        card,
        v4: true,
        v6: false,
        addresses: vec![(IpAddr::from([192, 0, 2, last]), 24)],
        sources: Vec::new(),
    }
}

fn core(host: &str, last: u8, seed: u64) -> Core {
    let mut core = Core::new(host.into(), seed);
    core.set_places(vec![place(1, last)], 0, &mut Vec::new());
    core
}

/// Several hosts on one network without loss or delay.
struct Lan {
    cores: Vec<Core>,
    now: u64,
    messages: usize,
}

impl Lan {
    fn new(hosts: &[&str]) -> Self {
        let cores = hosts
            .iter()
            .enumerate()
            .map(|(i, host)| core(host, i as u8 + 1, 77 + i as u64 * 1_000));
        Self {
            cores: cores.collect(),
            now: 0,
            messages: 0,
        }
    }

    fn deliver(&mut self, from: usize, out: Vec<Outgoing>) {
        for sent in out {
            self.messages += 1;
            assert!(self.messages < 10_000, "a storm of messages");
            let bytes = sent.message.write();
            assert!(bytes.len() <= MAX_MESSAGE);
            let last = self.cores[from].places[0].addresses[0].0;
            let IpAddr::V4(last) = last else {
                unreachable!("this network is IPv4");
            };
            let source = SocketAddr::from((last, super::super::PORT));
            for to in 0..self.cores.len() {
                let address = SocketAddr::from(([192, 0, 2, to as u8 + 1], super::super::PORT));
                if sent.to != To::Group && sent.to != To::One(address) {
                    continue;
                }
                let mut out = Vec::new();
                let message = Message::read(&bytes).unwrap();
                self.cores[to].receive(LINK, source, message, self.now, &mut out);
                self.deliver(to, out);
            }
        }
    }

    fn run(&mut self, until: u64) {
        while let Some((at, who)) = (0..self.cores.len())
            .filter_map(|i| Some((self.cores[i].wake()?, i)))
            .min()
            .filter(|(at, _)| *at <= until)
        {
            self.now = self.now.max(at);
            let mut out = Vec::new();
            self.cores[who].poll(self.now, &mut out);
            self.deliver(who, out);
        }
        self.now = until;
    }
}

fn service(name: &str, port: u16) -> Service {
    Service {
        name: name.into(),
        kind: "_rtsp._tcp".into(),
        subtypes: vec!["_ravenna_session".into()],
        port,
        txt: vec![("rate".into(), "48000".into())],
    }
}

#[test]
fn found_changed_and_gone() {
    let mut lan = Lan::new(&["a", "b"]);
    let advert = lan.cores[0].advertise(service("Studio Ä", 554), 0);
    let all = lan.cores[1].browse("_rtsp._tcp", None, 0);
    let sub = lan.cores[1].browse("_rtsp._tcp", Some("_ravenna_session"), 0);
    let other = lan.cores[1].browse("_rtsp._tcp", Some("_other"), 0);
    assert_eq!(lan.cores[0].advertised(advert), None);
    lan.run(3_000);
    assert_eq!(lan.cores[0].advertised(advert).as_deref(), Some("Studio Ä"));
    let found = lan.cores[1].found(all);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].name.as_str(), found[0].port), ("Studio Ä", 554));
    assert_eq!(found[0].addresses, [IpAddr::from([192, 0, 2, 1])]);
    assert_eq!(found[0].txt("RATE"), Some("48000"));
    assert_eq!(lan.cores[1].found(sub), found);
    assert!(lan.cores[1].found(other).is_empty());

    lan.cores[0].set_txt(advert, vec![("rate".into(), "96000".into())], lan.now);
    lan.run(6_000);
    let found = lan.cores[1].found(all);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].txt("rate"), Some("96000"));

    let mut out = Vec::new();
    lan.cores[0].withdraw(advert, lan.now, &mut out);
    lan.deliver(0, out);
    lan.run(7_500);
    assert!(lan.cores[1].found(all).is_empty());
}

#[test]
fn the_same_cassist_replaces_its_address_before_the_records_expire() {
    let fingerprint = "A".repeat(43);
    let cassist = |port| Service {
        name: "Cassist".into(),
        kind: "_cassist._tcp".into(),
        subtypes: Vec::new(),
        port,
        txt: vec![
            ("txtvers".into(), "1".into()),
            ("id".into(), fingerprint.clone()),
            ("protovers".into(), "1".into()),
        ],
    };
    let mut lan = Lan::new(&["a", "b"]);
    lan.cores[0].advertise(cassist(8443), 0);
    let browse = lan.cores[1].browse("_cassist._tcp", None, 0);
    lan.run(5_000);
    let first = &lan.cores[1].found(browse)[0];
    assert_eq!(
        (first.port, first.addresses.as_slice(), first.txt("id")),
        (
            8443,
            [IpAddr::from([192, 0, 2, 1])].as_slice(),
            Some(fingerprint.as_str())
        )
    );
    assert_eq!(first.txt("txtvers"), Some("1"));
    assert_eq!(first.txt("protovers"), Some("1"));
    // The same host moves. The new place is probed before it is told, and both
    // the goodbye and that flush leave the old address for one second each.
    lan.cores[0].set_places(vec![place(1, 9)], lan.now, &mut Vec::new());
    let id = lan.cores[0].adverts[0].id;
    lan.cores[0].withdraw(id, lan.now, &mut Vec::new());
    lan.cores[0].advertise(cassist(8444), lan.now);
    let probed = u64::from(PROBES) * PROBE_MS;
    lan.run(lan.now + probed + 2 * SECOND + 1);
    let found = lan.cores[1].found(browse);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].port, found[0].addresses.as_slice()),
        (8444, [IpAddr::from([192, 0, 2, 9])].as_slice())
    );
    assert_eq!(found[0].txt("id"), Some(fingerprint.as_str()));
    assert!(lan.now < 5_000 + u64::from(HOST_TTL) * SECOND);
}

#[test]
fn stays_while_the_host_answers_and_goes_when_it_does_not() {
    let mut lan = Lan::new(&["a", "b"]);
    lan.cores[0].advertise(service("x", 1), 0);
    let browse = lan.cores[1].browse("_rtsp._tcp", None, 0);
    lan.run(24 * HOUR);
    assert_eq!(lan.cores[1].found(browse).len(), 1);
    // Few messages in a whole day: only the 120 s records are renewed often.
    assert!(lan.messages < 4_000, "{}", lan.messages);
    // The host is unplugged without a goodbye.
    lan.cores[0] = core("c", 1, 5);
    lan.run(24 * HOUR + 121 * SECOND);
    assert!(lan.cores[1].found(browse).is_empty());
}

#[test]
fn equal_names_get_a_number() {
    let mut lan = Lan::new(&["same", "same", "third"]);
    let first = lan.cores[0].advertise(service("Desk", 1), 0);
    lan.run(5_000);
    let second = lan.cores[1].advertise(service("Desk", 2), lan.now);
    let browse = lan.cores[2].browse("_rtsp._tcp", None, lan.now);
    lan.run(15_000);
    assert_eq!(lan.cores[0].advertised(first).as_deref(), Some("Desk"));
    assert_eq!(lan.cores[1].advertised(second).as_deref(), Some("Desk (2)"));
    let found = lan.cores[2].found(browse);
    let ports: Vec<_> = found
        .iter()
        .map(|f| (f.name.as_str(), f.port, f.addresses[0]))
        .collect();
    assert_eq!(
        ports,
        [
            ("Desk", 1, IpAddr::from([192, 0, 2, 1])),
            ("Desk (2)", 2, IpAddr::from([192, 0, 2, 2]))
        ]
    );
}

#[test]
fn both_at_once_end_with_different_names() {
    let mut lan = Lan::new(&["same", "same"]);
    let first = lan.cores[0].advertise(service("Desk", 1), 0);
    let second = lan.cores[1].advertise(service("Desk", 2), 0);
    lan.run(20_000);
    let names = [
        lan.cores[0].advertised(first).unwrap(),
        lan.cores[1].advertised(second).unwrap(),
    ];
    assert_ne!(names[0], names[1]);
    assert_ne!(lan.cores[0].host_name, lan.cores[1].host_name);
}

#[test]
fn a_simple_resolver_gets_an_ordinary_answer() {
    let mut lan = Lan::new(&["a"]);
    lan.cores[0].advertise(service("x", 9), 0);
    lan.run(3_000);
    let query = Message {
        id: 4711,
        questions: vec![Question {
            name: service_name("_rtsp._tcp"),
            kind: wire::PTR,
            unicast: false,
        }],
        ..Message::default()
    };
    let from = SocketAddr::from(([192, 0, 2, 9], 40_000));
    let mut out = Vec::new();
    lan.cores[0].receive(LINK, from, query.clone(), 3_000, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].to, To::One(from));
    assert_eq!(
        (out[0].message.id, &out[0].message.questions),
        (4711, &query.questions)
    );
    let records = [&out[0].message.answers[..], &out[0].message.additional[..]].concat();
    assert_eq!(records.len(), 4);
    assert!(records.iter().all(|r| !r.flush && r.ttl <= LEGACY_TTL));
}

#[test]
fn unwanted_records_are_not_kept() {
    let mut lan = Lan::new(&["a", "b"]);
    lan.cores[0].advertise(service("x", 9), 0);
    lan.cores[1].browse("_other._tcp", None, 0);
    lan.run(5_000);
    assert_eq!(lan.cores[1].cache.len(), 0);
}

#[test]
fn long_names_stay_within_a_label() {
    let mut advert = Advert {
        id: 0,
        service: service(&"ä".repeat(31), 1),
        number: 12,
        kind: service_name("_rtsp._tcp"),
        instance: Name::default(),
        claim: Claim::new(0),
        told: None,
        changed: None,
        only_txt: false,
        shared: Vec::new(),
        unique: Vec::new(),
    };
    assert!(advert.label().len() <= 63 && advert.label().ends_with(" (12)"));
    advert.number = 1;
    assert_eq!(advert.label().len(), 62);
}

/// Random and damaged messages from others: no panic, and bounded memory and answers.
#[test]
fn hostile_messages_do_no_harm() {
    let mut lan = Lan::new(&["a", "b"]);
    lan.cores[0].advertise(service("x", 9), 0);
    let browse = lan.cores[0].browse("_rtsp._tcp", None, 0);
    lan.run(3_000);
    let kind = service_name("_rtsp._tcp");
    let from = SocketAddr::from(([192, 0, 2, 66], super::super::PORT));
    let mut now = 3_000;
    let mut sent = 0;
    for i in 0..3_000_u32 {
        now += 1;
        let name = kind.under(&[format!("n{i}").as_str()]);
        let record = |name: &Name, data| Record {
            name: name.clone(),
            flush: i % 2 == 0,
            ttl: u32::MAX,
            data,
        };
        let message = Message {
            response: true,
            answers: vec![
                record(&kind, Data::Ptr(name.clone())),
                // Points at itself, which must not be followed forever.
                record(
                    &name,
                    Data::Srv {
                        priority: 0,
                        weight: 0,
                        port: 1,
                        target: name.clone(),
                    },
                ),
                record(&name, Data::Txt(vec![vec![0xff; 255]; 3])),
            ],
            ..Message::default()
        };
        let mut bytes = message.write();
        if i % 3 == 0 {
            let at = lan.cores[0].random(bytes.len() as u64) as usize;
            bytes[at] ^= 1 << (i % 8);
        }
        let Ok(message) = Message::read(&bytes) else {
            continue;
        };
        let mut out = Vec::new();
        lan.cores[0].receive(LINK, from, message, now, &mut out);
        lan.cores[0].poll(now, &mut out);
        sent += out.len();
        // Two or three for each pointer of one sender.
        assert!(lan.cores[0].missing.len() <= 3 * 256);
    }
    assert!(lan.cores[0].cache.len() <= 1_024);
    assert!(sent < 3_000, "{sent}");
    // Its own name is still there, or has a number after a conflict.
    assert!(lan.cores[0].found(browse).len() < 1_024);
    // The same question again and again is answered once a second.
    let query = Message {
        questions: vec![Question {
            name: kind,
            kind: wire::PTR,
            unicast: false,
        }],
        ..Message::default()
    };
    let mut out = Vec::new();
    for _ in 0..1_000 {
        lan.cores[0].receive(LINK, from, query.clone(), now, &mut out);
        lan.cores[0].poll(now + 200, &mut out);
    }
    assert!(out.len() < 20, "{}", out.len());
}

fn ask(name: Name, kind: u16) -> Message {
    Message {
        questions: vec![Question {
            name,
            kind,
            unicast: false,
        }],
        ..Message::default()
    }
}

fn neighbour(last: u8, port: u16) -> SocketAddr {
    SocketAddr::from(([192, 0, 2, last], port))
}

/// One host that offers one service and has nothing left to do.
fn at_rest() -> Lan {
    let mut lan = Lan::new(&["a"]);
    lan.cores[0].advertise(service("x", 9), 0);
    lan.run(5_000);
    lan
}

#[test]
fn starts_with_few_messages_and_then_sleeps() {
    let mut lan = at_rest();
    assert_eq!(lan.messages, 5, "three probes and two announcements");
    assert_eq!(lan.cores[0].wake(), None);
    // What others say to each other wakes nobody a second time.
    let foreign = Message {
        response: true,
        answers: vec![Record {
            name: service_name("_other._tcp"),
            flush: false,
            ttl: OTHER_TTL,
            data: Data::Ptr(service_name("_other._tcp").under(&["y"])),
        }],
        ..Message::default()
    };
    let mut out = Vec::new();
    lan.cores[0].receive(LINK, neighbour(7, 5353), foreign, 5_000, &mut out);
    let other = ask(service_name("_other._tcp"), wire::PTR);
    lan.cores[0].receive(LINK, neighbour(7, 5353), other, 5_000, &mut out);
    assert!(out.is_empty());
    assert_eq!(lan.cores[0].wake(), None);
}

#[test]
fn a_simple_resolver_cannot_make_us_flood_somebody() {
    let mut lan = at_rest();
    let query = ask(service_name("_rtsp._tcp"), wire::PTR);
    // Behind a router, or forged: no answer to him, and none to the group.
    let mut out = Vec::new();
    let far = SocketAddr::from(([198, 51, 100, 1], 40_000));
    lan.cores[0].receive(LINK, far, query.clone(), 5_000, &mut out);
    lan.cores[0].poll(5_500, &mut out);
    assert!(out.is_empty());
    for i in 0..1_000 {
        let from = neighbour(9, 10_000 + i);
        lan.cores[0].receive(LINK, from, query.clone(), 6_000, &mut out);
    }
    assert_eq!(out.len(), MAX_DIRECT_EACH);
    for i in 0..200 {
        lan.cores[0].receive(LINK, neighbour(i, 10_000), query.clone(), 6_000, &mut out);
    }
    assert_eq!(out.len(), MAX_DIRECT);
    assert!(out.iter().all(|o| o.message.write().len() <= MAX_MESSAGE));
    let counts = lan.cores[0].counts();
    assert_eq!((counts.sent, counts.refused), (20, 1_180));
}

/// Section 5.4, and section 11 for somebody elsewhere.
#[test]
fn who_wants_an_answer_alone_gets_it_if_the_others_know() {
    let mut query = ask(service_name("_rtsp._tcp"), wire::PTR);
    query.questions[0].unicast = true;
    let near = neighbour(9, 5353);
    let far = SocketAddr::from(([198, 51, 100, 1], 5353));
    // The announcement was at about 2 s; a quarter of the shortest life time is 30 s, but
    // that of a pointer to a service is 1,125 s.
    for (at, from, to) in [
        (9_000, near, To::One(near)),
        (9_000, far, To::Group),
        (1_200_000, near, To::Group),
    ] {
        let mut lan = at_rest();
        let mut out = Vec::new();
        lan.cores[0].receive(LINK, from, query.clone(), at, &mut out);
        lan.cores[0].poll(at + 200, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].to, to);
        assert!(out[0].message.questions.is_empty());
        assert!(out[0].message.additional.iter().any(|r| r.flush));
    }
}

#[test]
fn a_storm_of_probes_gets_few_answers() {
    let mut lan = at_rest();
    let mut probe = ask(service_name("_rtsp._tcp"), wire::ANY);
    probe.authority.push(Record {
        name: service_name("_rtsp._tcp"),
        flush: false,
        ttl: 120,
        data: Data::Txt(Vec::new()),
    });
    let mut out = Vec::new();
    for i in 0..1_000 {
        lan.cores[0].receive(LINK, neighbour(9, 5353), probe.clone(), 7_000 + i, &mut out);
        lan.cores[0].poll(7_000 + i, &mut out);
    }
    assert!((1..=4).contains(&out.len()), "{}", out.len());
}

#[test]
fn says_what_does_not_exist() {
    let mut lan = at_rest();
    for (name, kind, types) in [
        // The bits of A, and of TXT and SRV (RFC 4034, section 4.1.2).
        (Name::new(["a", "local"]), wire::AAAA, &[0, 1, 0x40][..]),
        (
            service_name("_rtsp._tcp").under(&["x"]),
            wire::A,
            &[0, 5, 0, 0, 0x80, 0, 0x40][..],
        ),
    ] {
        let mut out = Vec::new();
        let query = ask(name.clone(), kind);
        lan.cores[0].receive(LINK, neighbour(9, 5353), query, 7_000, &mut out);
        lan.cores[0].poll(7_200, &mut out);
        assert_eq!(out.len(), 1);
        let answer = &out[0].message.answers[0];
        assert_eq!((answer.data.kind(), &answer.name), (47, &name));
        assert!(answer.data.bytes().ends_with(types));
    }
    // Of names that are not ours, we know nothing.
    let mut out = Vec::new();
    let query = ask(Name::new(["b", "local"]), wire::AAAA);
    lan.cores[0].receive(LINK, neighbour(9, 5353), query, 7_000, &mut out);
    lan.cores[0].poll(7_200, &mut out);
    assert!(out.is_empty());
}

#[test]
fn waits_for_all_that_the_asker_knows() {
    let mut lan = at_rest();
    let kind = service_name("_rtsp._tcp");
    let mut query = ask(kind.clone(), wire::PTR);
    query.truncated = true;
    let known = |ttl| Message {
        answers: vec![Record {
            name: kind.clone(),
            flush: false,
            ttl,
            data: Data::Ptr(kind.under(&["x"])),
        }],
        ..Message::default()
    };
    let from = neighbour(9, 5353);
    // Known for long enough: no answer. Nearly expired: one.
    for (at, ttl, answers) in [(7_000, 4_000, 0), (17_000, 100, 1)] {
        let mut out = Vec::new();
        lan.cores[0].receive(LINK, from, query.clone(), at, &mut out);
        lan.cores[0].poll(at + 200, &mut out);
        assert!(out.is_empty());
        lan.cores[0].receive(LINK, from, known(ttl), at + 200, &mut out);
        lan.cores[0].poll(at + 3_000, &mut out);
        assert_eq!(out.len(), answers);
    }
}

#[test]
fn answers_that_come_together_go_together() {
    let mut lan = at_rest();
    let mut out = Vec::new();
    for name in [
        service_name("_rtsp._tcp"),
        service_name("_rtsp._tcp").under(&["_ravenna_session", "_sub"]),
        Name::new(["_services", "_dns-sd", "_udp", "local"]),
    ] {
        let query = ask(name, wire::PTR);
        lan.cores[0].receive(LINK, neighbour(9, 5353), query, 7_000, &mut out);
    }
    lan.cores[0].poll(7_200, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].message.answers.len(), 3);
}

#[test]
fn one_sender_cannot_fill_the_memory() {
    let mut lan = Lan::new(&["a"]);
    let browse = lan.cores[0].browse("_rtsp._tcp", None, 0);
    let kind = service_name("_rtsp._tcp");
    let offer = |name: &str| {
        let instance = kind.under(&[name]);
        let host = Name::new([name, "local"]);
        let record = |name: &Name, data| Record {
            name: name.clone(),
            flush: false,
            ttl: 4_500,
            data,
        };
        let server = Data::Srv {
            priority: 0,
            weight: 0,
            port: 1,
            target: host.clone(),
        };
        Message {
            response: true,
            answers: vec![
                record(&kind, Data::Ptr(instance.clone())),
                record(&instance, server),
                record(&instance, Data::Txt(vec![vec![7; 255]; 30])),
                record(&host, Data::A(Ipv4Addr::new(192, 0, 2, 8))),
            ],
            ..Message::default()
        }
    };
    let mut out = Vec::new();
    for i in 0..3_000 {
        let message = offer(&format!("n{i}"));
        lan.cores[0].receive(LINK, neighbour(66, 5353), message, 100, &mut out);
    }
    lan.cores[0].receive(LINK, neighbour(8, 5353), offer("honest"), 100, &mut out);
    lan.cores[0].poll(200, &mut out);
    let found = lan.cores[0].found(browse);
    assert!(found.iter().any(|f| f.name == "honest"));
    assert!(found.len() < 200, "{}", found.len());
}

#[test]
fn a_goodbye_is_said_twice_but_not_to_what_is_back() {
    for back in [false, true] {
        let mut lan = at_rest();
        let id = lan.cores[0].adverts[0].id;
        let mut out = Vec::new();
        lan.cores[0].withdraw(id, 5_000, &mut out);
        assert_eq!(out.len(), 1);
        if back {
            lan.cores[0].advertise(service("x", 9), 5_000);
        }
        let mut goodbyes = 0;
        while let Some(at) = lan.cores[0].wake() {
            assert!(at < 20_000);
            let mut out = Vec::new();
            lan.cores[0].poll(at, &mut out);
            goodbyes += out
                .iter()
                .filter(|o| o.message.answers.iter().any(|r| r.ttl == 0))
                .count();
        }
        assert_eq!(goodbyes, usize::from(!back));
    }
}

#[test]
fn many_services_stay_within_a_frame() {
    // `deliver` checks the length of each message.
    let mut lan = Lan::new(&["a", "b"]);
    for i in 0..60 {
        let name = format!("A stream with a rather long name, number {i}");
        lan.cores[0].advertise(service(&name, 9), 0);
    }
    lan.run(5_000);
    let browse = lan.cores[1].browse("_rtsp._tcp", None, 5_000);
    lan.run(30_000);
    assert_eq!(lan.cores[1].found(browse).len(), 60);
}

fn records(out: &[Outgoing]) -> Vec<Record> {
    let messages = out.iter().map(|o| &o.message);
    messages
        .flat_map(|m| m.answers.iter().chain(&m.additional).cloned())
        .collect()
}

fn ips(records: &[Record]) -> Vec<IpAddr> {
    let mut all: Vec<_> = records
        .iter()
        .filter_map(|r| match r.data {
            Data::A(ip) => Some(ip.into()),
            Data::Aaaa(ip) => Some(ip.into()),
            _ => None,
        })
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

fn drain(core: &mut Core, until: u64) -> Vec<Outgoing> {
    let mut out = Vec::new();
    while let Some(at) = core.wake().filter(|at| *at <= until) {
        core.poll(at, &mut out);
        assert!(out.len() < 1_000);
    }
    out
}

/// Section 6.2: each card tells its own addresses, in both worlds, and nothing else.
#[test]
fn each_card_tells_only_its_own_addresses() {
    let v6 = IpAddr::from(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1));
    let mut core = Core::new("a".into(), 5);
    let mut first = place(1, 1);
    first.v6 = true;
    first.addresses.push((v6, 64));
    let mut second = place(2, 0);
    second.addresses = vec![(IpAddr::from([198, 51, 100, 7]), 24)];
    core.set_places(vec![first, second], 0, &mut Vec::new());
    core.advertise(service("x", 9), 0);
    let out = drain(&mut core, 5_000);
    // Three probes and two announcements on each of three links.
    assert_eq!(out.len(), 15);
    for sent in &out {
        let mut all = records(std::slice::from_ref(sent));
        all.extend(sent.message.authority.iter().cloned());
        if all.is_empty() {
            continue;
        }
        let expected = if sent.link.card == 1 {
            vec![IpAddr::from([192, 0, 2, 1]), v6]
        } else {
            vec![IpAddr::from([198, 51, 100, 7])]
        };
        assert_eq!(ips(&all), expected);
    }
    // Both kinds exist on the first card, only one on the second.
    let mut out = Vec::new();
    let query = ask(Name::new(["a", "local"]), wire::AAAA);
    let on = |card, v6| Link { card, v6 };
    let from = SocketAddr::from((Ipv6Addr::LOCALHOST, 5353));
    core.receive(on(1, true), from, query.clone(), 7_000, &mut out);
    assert_eq!(out[0].message.answers[0].data.kind(), wire::AAAA);
    assert_eq!(ips(&records(&out)).len(), 2);
    let mut out = Vec::new();
    core.receive(on(2, false), neighbour(9, 5353), query, 7_000, &mut out);
    assert_eq!(out[0].message.answers[0].data.kind(), wire::NSEC);
}

/// Section 8: a card that comes or changes is told everything; one that goes gets a goodbye.
#[test]
fn cards_come_change_and_go() {
    let mut core = core("a", 1, 5);
    core.advertise(service("x", 9), 0);
    drain(&mut core, 5_000);
    let mut out = Vec::new();
    core.set_places(vec![place(1, 1), place(2, 50)], 5_000, &mut out);
    assert!(out.is_empty(), "nothing is gone");
    let out = drain(&mut core, 10_000);
    assert_eq!(out.iter().filter(|o| o.link.card == 2).count(), 5);
    assert_eq!(core.advertised(1).as_deref(), Some("x"));

    // Another address: the old one ends at once, the new one is told.
    let mut out = Vec::new();
    core.set_places(vec![place(1, 1), place(2, 51)], 10_000, &mut out);
    let gone = records(&out);
    assert_eq!((gone.len(), gone[0].ttl), (1, 0));
    assert_eq!(ips(&gone), [IpAddr::from([192, 0, 2, 50])]);
    let new: Vec<_> = drain(&mut core, 15_000);
    let new: Vec<_> = new.into_iter().filter(|o| o.link.card == 2).collect();
    assert_eq!(ips(&records(&new)), [IpAddr::from([192, 0, 2, 51])]);

    // The card goes: goodbye for all, only there.
    let mut out = Vec::new();
    core.set_places(vec![place(1, 1)], 15_000, &mut out);
    assert!(out.iter().all(|o| o.link.card == 2));
    let gone = records(&out);
    assert!(gone.len() >= 5 && gone.iter().all(|r| r.ttl == 0));
    drain(&mut core, 20_000);

    // Without any card: silent and asleep, and back again with one.
    core.set_places(Vec::new(), 20_000, &mut Vec::new());
    assert!(drain(&mut core, 25_000).is_empty());
    assert_eq!((core.wake(), core.advertised(1)), (None, None));
    core.set_places(vec![place(4, 9)], 25_000, &mut Vec::new());
    assert_eq!(drain(&mut core, 30_000).len(), 5);
    assert_eq!(core.advertised(1).as_deref(), Some("x"));
}

#[test]
fn what_was_found_on_a_card_goes_with_it() {
    let mut lan = Lan::new(&["a", "b"]);
    lan.cores[0].advertise(service("x", 9), 0);
    let browse = lan.cores[1].browse("_rtsp._tcp", None, 0);
    lan.run(5_000);
    assert_eq!(lan.cores[1].found(browse)[0].card, 1);
    lan.cores[1].set_places(vec![place(2, 2)], 5_000, &mut Vec::new());
    assert!(lan.cores[1].found(browse).is_empty());
    assert_eq!(lan.cores[1].cache.len(), 0);
}

/// Section 7.3: who has just asked the same saves us the question.
#[test]
fn does_not_repeat_the_question_of_others() {
    let kind = service_name("_rtsp._tcp");
    for (from, unicast, saved) in [(9, false, true), (9, true, false), (1, false, false)] {
        let mut core = core("a", 1, 5);
        core.browse("_rtsp._tcp", None, 0);
        let mut query = ask(kind.clone(), wire::PTR);
        query.questions[0].unicast = unicast;
        core.receive(LINK, neighbour(from, 5353), query, 10, &mut Vec::new());
        assert_eq!(drain(&mut core, 200).is_empty(), saved);
        // The next one is asked in any case.
        assert!(!drain(&mut core, 1_500).is_empty());
    }
}

/// Sections 6.6 and 7.4.
#[test]
fn corrects_short_lives_and_does_not_repeat_equal_answers() {
    let kind = service_name("_rtsp._tcp");
    let pointer = |ttl| Message {
        response: true,
        answers: vec![Record {
            name: kind.clone(),
            flush: false,
            ttl,
            data: Data::Ptr(kind.under(&["x"])),
        }],
        ..Message::default()
    };
    for (ttl, said) in [(0, 1), (100, 1), (OTHER_TTL, 0)] {
        let mut lan = at_rest();
        let mut out = Vec::new();
        lan.cores[0].receive(LINK, neighbour(9, 5353), pointer(ttl), 7_000, &mut out);
        lan.cores[0].poll(7_200, &mut out);
        assert_eq!(out.len(), said, "{ttl}");
    }
    // Our answer waits its 20 to 120 ms, and somebody else gives the same.
    let mut lan = at_rest();
    let mut out = Vec::new();
    let query = ask(kind.clone(), wire::PTR);
    lan.cores[0].receive(LINK, neighbour(9, 5353), query, 7_000, &mut out);
    lan.cores[0].receive(
        LINK,
        neighbour(8, 5353),
        pointer(OTHER_TTL),
        7_001,
        &mut out,
    );
    lan.cores[0].poll(7_200, &mut out);
    assert!(out.is_empty());
}

/// Section 8.3: ten changes a minute at most, and the last one counts.
#[test]
fn many_changes_are_told_together() {
    let mut lan = at_rest();
    let mut out = Vec::new();
    for i in 0..600_u64 {
        let now = 10_000 + i * 100;
        let txt = vec![("n".into(), i.to_string())];
        lan.cores[0].set_txt(1, txt, now);
        lan.cores[0].poll(now, &mut out);
    }
    out.extend(drain(&mut lan.cores[0], 90_000));
    // Each change is told twice.
    assert!((4..=24).contains(&out.len()), "{}", out.len());
    let last = records(&out[out.len() - 1..]);
    assert!(last
        .iter()
        .any(|r| r.data == Data::Txt(vec![b"n=599".to_vec()])));
}

#[test]
fn a_kept_name_goes_on_with_its_number() {
    for (name, rest, number) in [
        ("Desk", "Desk", 1),
        ("Desk (2)", "Desk", 2),
        ("Desk (12)", "Desk", 12),
        ("Desk (1)", "Desk (1)", 1),
        ("Desk (02)", "Desk (02)", 1),
        ("Desk (x)", "Desk (x)", 1),
        (" (3)", " (3)", 1),
        ("Desk (99999999999)", "Desk (99999999999)", 1),
    ] {
        let mut cut = name.to_owned();
        assert_eq!((split_number(&mut cut), cut.as_str()), (number, rest));
    }
    let mut lan = Lan::new(&["a"]);
    let id = lan.cores[0].advertise(service("Desk (2)", 9), 0);
    lan.run(3_000);
    assert_eq!(lan.cores[0].advertised(id).as_deref(), Some("Desk (2)"));
}

/// RFC 6763, section 5.
#[test]
fn the_best_server_counts() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    let kind = service_name("_rtsp._tcp");
    let instance = kind.under(&["x"]);
    let host = Name::new(["b", "local"]);
    let record = |name: &Name, data| Record {
        name: name.clone(),
        flush: false,
        ttl: 120,
        data,
    };
    let server = |priority, weight, port| {
        let target = host.clone();
        record(
            &instance,
            Data::Srv {
                priority,
                weight,
                port,
                target,
            },
        )
    };
    let message = Message {
        response: true,
        answers: vec![
            record(&kind, Data::Ptr(instance.clone())),
            server(5, 100, 1),
            server(1, 0, 2),
            server(1, 100, 3),
            record(&instance, Data::Txt(Vec::new())),
            record(&host, Data::A(Ipv4Addr::new(192, 0, 2, 9))),
        ],
        ..Message::default()
    };
    core.receive(LINK, neighbour(9, 5353), message, 10, &mut Vec::new());
    let found = core.found(browse);
    assert_eq!((found.len(), found[0].port), (1, 3));
}

/// Section 10.2: a part of our addresses would make others forget the rest.
#[test]
fn our_addresses_stay_together() {
    let mut core = Core::new("a".into(), 5);
    let mut both = place(1, 1);
    both.addresses.push((IpAddr::from([192, 0, 2, 2]), 24));
    core.set_places(vec![both], 0, &mut Vec::new());
    core.advertise(service("x", 9), 0);
    drain(&mut core, 5_000);
    let host = Name::new(["a", "local"]);
    let mut query = ask(host.clone(), wire::A);
    query.answers = vec![address_record(&host, IpAddr::from([192, 0, 2, 1]))];
    let mut out = Vec::new();
    core.receive(LINK, neighbour(9, 5353), query, 7_000, &mut out);
    assert_eq!(ips(&records(&out)).len(), 2);
}

#[test]
fn our_own_services_with_one_name_get_numbers() {
    let mut lan = Lan::new(&["a", "b"]);
    // Somebody else has the second number already.
    lan.cores[1].advertise(service("Same (2)", 7), 0);
    lan.run(3_000);
    let ids: Vec<_> = (0..3)
        .map(|i| lan.cores[0].advertise(service("Same", 10 + i), 3_000))
        .collect();
    let mut other = service("Same", 20);
    other.kind = "_http._tcp".into();
    let other = lan.cores[0].advertise(other, 3_000);
    lan.run(20_000);
    let mut names: Vec<_> = ids
        .iter()
        .map(|id| lan.cores[0].advertised(*id).unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["Same", "Same (3)", "Same (4)"]);
    // Another kind of service is another name.
    assert_eq!(lan.cores[0].advertised(other).as_deref(), Some("Same"));
    let browse = lan.cores[1].browse("_rtsp._tcp", None, 20_000);
    lan.run(25_000);
    let found = lan.cores[1].found(browse);
    let ports: std::collections::HashSet<_> = found.iter().map(|f| f.port).collect();
    assert_eq!((found.len(), ports.len()), (4, 4));
}

/// Two cards in one network hear each other. Others there must end up knowing both
/// addresses, although each card tells only its own (sections 6.2 and 10.2).
#[test]
fn two_cards_in_one_network_do_not_hide_each_other() {
    let mut ours = Core::new("a".into(), 5);
    ours.set_places(vec![place(1, 1), place(2, 2)], 0, &mut Vec::new());
    ours.advertise(service("x", 9), 0);
    let mut other = core("b", 9, 6);
    let browse = other.browse("_rtsp._tcp", None, 0);
    let (mut now, mut messages) = (0, 0);
    while let Some(at) = [ours.wake(), other.wake()].into_iter().flatten().min() {
        now = now.max(at);
        if now > 200_000 {
            break;
        }
        let mut queue = Vec::new();
        let mut out = Vec::new();
        ours.poll(now, &mut out);
        queue.extend(out.drain(..).map(|o| (true, o)));
        other.poll(now, &mut out);
        queue.extend(out.drain(..).map(|o| (false, o)));
        while let Some((from_us, sent)) = queue.pop() {
            messages += 1;
            assert!(messages < 2_000, "our cards answer each other for ever");
            let message = Message::read(&sent.message.write()).unwrap();
            let last = if from_us { sent.link.card as u8 } else { 9 };
            let source = neighbour(last, 5353);
            let mut out = Vec::new();
            for card in [1, 2] {
                // A card does not hear itself here; on Linux it does, which changes nothing.
                if !from_us || u32::from(last) != card {
                    let link = Link { card, v6: false };
                    ours.receive(link, source, message.clone(), now, &mut out);
                }
            }
            queue.extend(out.drain(..).map(|o| (true, o)));
            if from_us {
                other.receive(LINK, source, message, now, &mut out);
                queue.extend(out.drain(..).map(|o| (false, o)));
            }
        }
    }
    assert_eq!(
        ours.advertised(1).as_deref(),
        Some("x"),
        "no conflict with ourselves"
    );
    let found = other.found(browse);
    assert_eq!(found.len(), 1);
    println!("messages {messages}, addresses {:?}", found[0].addresses);
    assert_eq!(found[0].addresses.len(), 2);
}

/// Cable and Wi-Fi at home: our cards 1 and 2, and a neighbour with the last number 9.
struct Home {
    ours: Core,
    other: Core,
    now: u64,
    messages: usize,
}

impl Home {
    /// `off`: this card of ours is not connected.
    fn deliver(&mut self, queue: Vec<(bool, Outgoing)>, off: Option<u32>) {
        let mut queue = std::collections::VecDeque::from(queue);
        while let Some((from_us, sent)) = queue.pop_front() {
            if from_us && Some(sent.link.card) == off {
                continue;
            }
            self.messages += 1;
            let message = Message::read(&sent.message.write()).unwrap();
            let last = if from_us { sent.link.card as u8 } else { 9 };
            let reaches =
                |last: u8| sent.to == To::Group || sent.to == To::One(neighbour(last, 5353));
            let mut out = Vec::new();
            for place in [1, 2] {
                if Some(place) != off && last != place as u8 && reaches(place as u8) {
                    let link = Link {
                        card: place,
                        v6: false,
                    };
                    let from = neighbour(last, 5353);
                    self.ours
                        .receive(link, from, message.clone(), self.now, &mut out);
                }
            }
            queue.extend(out.drain(..).map(|o| (true, o)));
            if from_us && reaches(9) {
                let from = neighbour(last, 5353);
                self.other.receive(LINK, from, message, self.now, &mut out);
                queue.extend(out.drain(..).map(|o| (false, o)));
            }
        }
    }

    /// Calls `look` after everything that happens.
    fn run(&mut self, until: u64, off: Option<u32>, mut look: impl FnMut(&Self)) {
        while let Some(at) = [self.ours.wake(), self.other.wake()]
            .into_iter()
            .flatten()
            .min()
            .filter(|at| *at <= until)
        {
            self.now = self.now.max(at);
            let (mut a, mut b) = (Vec::new(), Vec::new());
            self.ours.poll(self.now, &mut a);
            self.other.poll(self.now, &mut b);
            let a = a.into_iter().map(|o| (true, o));
            self.deliver(a.chain(b.into_iter().map(|o| (false, o))).collect(), off);
            look(self);
        }
        self.now = until;
    }
}

/// One of two cards in one network goes and comes back, whether its goodbye still gets out or
/// not. Nothing goes missing in either list for a moment, since the other card is still there.
#[test]
fn one_of_two_cards_in_one_network_can_leave_and_come_back() {
    for (seed, goes, goodbye) in (0..20).flat_map(|seed| {
        [(1, true), (1, false), (2, true), (2, false)].map(|(card, bye)| (seed, card, bye))
    }) {
        let case = format!("seed {seed}, card {goes} goes, goodbye {goodbye}");
        let stays = 3 - goes;
        let both = || vec![place(1, 1), place(2, 2)];
        let mut ours = Core::new("a".into(), seed);
        ours.set_places(both(), 0, &mut Vec::new());
        ours.advertise(service("ours", 9), 0);
        let mut other = core("b", 9, seed + 100);
        other.advertise(service("other", 7), 0);
        let we_see = ours.browse("_rtsp._tcp", None, 0);
        let they_see = other.browse("_rtsp._tcp", None, 0);
        let mut home = Home {
            ours,
            other,
            now: 0,
            messages: 0,
        };
        let told = move |home: &Home| {
            let found = home.other.found(they_see);
            let ours = found.into_iter().find(|f| f.name == "ours");
            ours.map_or(Vec::new(), |f| f.addresses)
        };
        let seen = move |home: &Home| {
            let found = home.ours.found(we_see).into_iter();
            let cards = found.filter(|f| f.name == "other").map(|f| f.card);
            cards.collect::<Vec<_>>()
        };
        let ip = |last: u32| IpAddr::from([192, 0, 2, last as u8]);
        home.run(100_000, None, |_| ());
        assert_eq!(
            (told(&home), seen(&home)),
            (vec![ip(1), ip(2)], vec![1, 2]),
            "{case}"
        );

        let mut out = Vec::new();
        home.ours
            .set_places(vec![place(stays, stays as u8)], home.now, &mut out);
        let off = (!goodbye).then_some(goes);
        home.deliver(out.into_iter().map(|o| (true, o)).collect(), off);
        let still = |home: &Home| {
            assert!(told(home).contains(&ip(stays)), "{case}, at {}", home.now);
            assert!(seen(home).contains(&stays), "{case}, at {}", home.now);
        };
        home.run(103_000, Some(goes), still);
        // The address that is gone does not stay in the list.
        assert_eq!(
            (told(&home), seen(&home)),
            (vec![ip(stays)], vec![stays]),
            "{case}"
        );
        home.run(200_000, Some(goes), still);

        let mut out = Vec::new();
        home.ours.set_places(both(), home.now, &mut out);
        home.deliver(out.into_iter().map(|o| (true, o)).collect(), None);
        home.run(203_000, None, still);
        assert_eq!(
            (told(&home), seen(&home)),
            (vec![ip(1), ip(2)], vec![1, 2]),
            "{case}"
        );
        assert!(home.messages < 200, "{case}: {} messages", home.messages);
        assert_eq!(home.ours.advertised(1).as_deref(), Some("ours"), "{case}");
    }
}

/// The same, but one card misses what was asked: it hears the answer of the other one,
/// which makes everybody forget its address, and tells it again.
#[test]
fn a_card_rescues_its_address_from_the_other_one() {
    let mut ours = Core::new("a".into(), 5);
    ours.set_places(vec![place(1, 1), place(2, 2)], 0, &mut Vec::new());
    ours.advertise(service("x", 9), 0);
    drain(&mut ours, 5_000);
    let link = |card| Link { card, v6: false };
    let mut out = Vec::new();
    let query = ask(Name::new(["a", "local"]), wire::A);
    ours.receive(link(1), neighbour(9, 5353), query, 10_000, &mut out);
    assert_eq!(
        (out.len(), ips(&records(&out))),
        (1, vec![[192, 0, 2, 1].into()])
    );
    let answer = out.remove(0).message;
    ours.receive(
        link(2),
        neighbour(1, 5353),
        answer.clone(),
        10_000,
        &mut out,
    );
    out.extend(drain(&mut ours, 10_900));
    assert_eq!((out.len(), out[0].link), (1, link(2)));
    assert_eq!(ips(&records(&out)), [IpAddr::from([192, 0, 2, 2])]);
    // The first card has just told its own, so this does not go on for ever.
    let rescue = out.remove(0).message;
    ours.receive(link(1), neighbour(2, 5353), rescue, 10_100, &mut out);
    out.extend(drain(&mut ours, 60_000));
    assert!(out.is_empty());
    // A false one that repeats our address makes us say at most one message a second.
    for i in 0..5_000 {
        let from = neighbour(66, 5353);
        ours.receive(link(2), from, answer.clone(), 60_000 + i, &mut out);
        ours.poll(60_000 + i, &mut out);
    }
    assert!(out.len() <= 6, "{}", out.len());
}

/// What waited when something changed must not go out with the old values.
#[test]
fn nothing_old_goes_out_after_a_change() {
    let old_txt = Data::Txt(vec![b"rate=48000".to_vec()]);
    let kind = service_name("_rtsp._tcp");
    // New details.
    let mut lan = at_rest();
    let mut out = Vec::new();
    lan.cores[0].receive(
        LINK,
        neighbour(9, 5353),
        ask(kind.clone(), wire::PTR),
        10_000,
        &mut out,
    );
    lan.cores[0].set_txt(1, vec![("rate".into(), "96000".into())], 10_001);
    out.extend(drain(&mut lan.cores[0], 20_000));
    assert!(records(&out).iter().all(|r| r.data != old_txt));
    // Another address on the same card.
    let mut lan = at_rest();
    let mut out = Vec::new();
    lan.cores[0].receive(
        LINK,
        neighbour(9, 5353),
        ask(kind, wire::PTR),
        10_000,
        &mut out,
    );
    lan.cores[0].set_places(vec![place(1, 77)], 10_001, &mut Vec::new());
    out.extend(drain(&mut lan.cores[0], 20_000));
    assert_eq!(ips(&records(&out)), [IpAddr::from([192, 0, 2, 77])]);
}

/// Wi-Fi and repeaters bring our own messages back, perhaps after a change.
#[test]
fn our_own_echo_is_no_conflict() {
    let mut lan = Lan::new(&["a"]);
    lan.cores[0].advertise(service("x", 9), 0);
    let mut said = drain(&mut lan.cores[0], 5_000);
    lan.cores[0].set_txt(1, vec![("rate".into(), "96000".into())], 5_000);
    said.extend(drain(&mut lan.cores[0], 5_100));
    lan.cores[0].set_places(vec![place(1, 77)], 5_100, &mut said);
    let mut now = 5_200;
    for _ in 0..3 {
        for sent in &said {
            now += 40;
            let message = Message::read(&sent.message.write()).unwrap();
            let mut out = Vec::new();
            lan.cores[0].receive(LINK, neighbour(1, 5353), message, now, &mut out);
            lan.cores[0].poll(now, &mut out);
        }
    }
    drain(&mut lan.cores[0], 60_000);
    assert_eq!(lan.cores[0].advertised(1).as_deref(), Some("x"));
    assert_eq!(lan.cores[0].host_name.text(), "a.local");
}

#[test]
fn a_goodbye_is_said_also_while_names_are_checked_again() {
    let mut lan = at_rest();
    lan.cores[0].set_places(vec![place(1, 1), place(2, 2)], 5_000, &mut Vec::new());
    let mut out = Vec::new();
    lan.cores[0].withdraw(1, 5_001, &mut out);
    assert!(out.iter().any(|o| o.link.card == 1));
    assert!(records(&out).iter().all(|r| r.ttl == 0));

    let mut lan = at_rest();
    lan.cores[0].set_places(vec![place(1, 1), place(2, 2)], 5_000, &mut Vec::new());
    let mut out = Vec::new();
    lan.cores[0].set_places(vec![place(2, 2)], 5_001, &mut out);
    assert!(records(&out).len() >= 5 && out.iter().all(|o| o.link.card == 1));
}

/// Nobody has heard of what was never told.
#[test]
fn no_goodbye_for_what_was_never_told() {
    let mut core = core("a", 1, 5);
    let id = core.advertise(service("x", 9), 0);
    let mut out = drain(&mut core, 400);
    out.clear();
    core.withdraw(id, 400, &mut out);
    assert!(out.is_empty());
}

#[test]
fn a_goodbye_for_one_address_keeps_the_others() {
    let mut core = Core::new("a".into(), 5);
    let mut both = place(1, 1);
    both.addresses.push((IpAddr::from([192, 0, 2, 2]), 24));
    core.set_places(vec![both], 0, &mut Vec::new());
    core.advertise(service("x", 9), 0);
    drain(&mut core, 5_000);
    let mut out = Vec::new();
    core.set_places(vec![place(1, 1)], 5_000, &mut out);
    // Together, since the flush bit says "the whole truth" (section 10.2).
    assert_eq!(out.len(), 1);
    let told: Vec<_> = records(&out)
        .into_iter()
        .map(|r| (r.data, r.ttl, r.flush))
        .collect();
    let ip = |last| Data::A(Ipv4Addr::new(192, 0, 2, last));
    assert_eq!(told, [(ip(1), HOST_TTL, true), (ip(2), 0, true)]);
}

fn offer(name: &str, flush: bool, ttl: u32) -> Message {
    let kind = service_name("_rtsp._tcp");
    let instance = kind.under(&[name]);
    let host = Name::new([name, "local"]);
    let record = |name: &Name, flush, data| Record {
        name: name.clone(),
        flush,
        ttl,
        data,
    };
    let server = Data::Srv {
        priority: 0,
        weight: 0,
        port: 1,
        target: host.clone(),
    };
    Message {
        response: true,
        answers: vec![
            record(&kind, flush, Data::Ptr(instance.clone())),
            record(&instance, true, server),
            record(&instance, true, Data::Txt(Vec::new())),
            record(&host, true, Data::A(Ipv4Addr::new(192, 0, 2, 8))),
        ],
        ..Message::default()
    }
}

/// A list that belongs to many is never "the whole truth" of one (section 10.2).
#[test]
fn one_sender_cannot_remove_the_others_from_the_list() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    core.receive(
        LINK,
        neighbour(8, 5353),
        offer("honest", false, 4_500),
        100,
        &mut Vec::new(),
    );
    core.receive(
        LINK,
        neighbour(66, 5353),
        offer("bad", true, 4_500),
        5_000,
        &mut Vec::new(),
    );
    drain(&mut core, 10_000);
    assert_eq!(core.found(browse).len(), 2);
}

/// The answers to a simple resolver go to him alone, so his question does not save ours.
#[test]
fn a_simple_resolver_does_not_silence_our_search() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let query = ask(service_name("_rtsp._tcp"), wire::PTR);
    core.receive(LINK, neighbour(9, 40_000), query, 10, &mut Vec::new());
    assert_eq!(drain(&mut core, 200).len(), 1);
}

/// Short lives and services that lack something must not make us ask without end.
#[test]
fn hostile_records_do_not_make_us_ask_much() {
    for (ttl, whole) in [(1, true), (2, true), (4_500, false), (1, false)] {
        let mut core = core("a", 1, 5);
        core.browse("_rtsp._tcp", None, 0);
        drain(&mut core, 1_000);
        let mut out = Vec::new();
        let mut heard = 0;
        for now in 1_000..11_000_u64 {
            if now % 20 == 0 {
                let mut message = offer(&format!("n{}", now % 5_000), false, ttl);
                if !whole {
                    message.answers.truncate(1);
                }
                heard += message.write().len();
                core.receive(LINK, neighbour(66, 5353), message, now, &mut out);
            }
            if core.wake().is_some_and(|at| at <= now) {
                core.poll(now, &mut out);
            }
        }
        let said: usize = out.iter().map(|o| o.message.write().len()).sum();
        println!(
            "ttl {ttl} whole {whole}: {} messages, {said} bytes for {heard}",
            out.len()
        );
        // At most five looks a second in these ten seconds, joined, and never more than we
        // heard.
        assert!(
            out.len() <= 55 && said <= heard,
            "{} {said} {heard}",
            out.len()
        );
    }
}

/// When a pointer is asked for again, what is known goes along (section 7.1), so that
/// not everybody answers.
#[test]
fn asking_again_tells_what_is_known() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    core.receive(
        LINK,
        neighbour(8, 5353),
        offer("soon", false, 100),
        100,
        &mut Vec::new(),
    );
    core.receive(
        LINK,
        neighbour(8, 5353),
        offer("long", false, 4_500),
        100,
        &mut Vec::new(),
    );
    let kind = service_name("_rtsp._tcp");
    let out = drain(&mut core, 90_000);
    let again: Vec<_> = out
        .iter()
        .filter(|o| {
            o.message
                .questions
                .iter()
                .any(|q| q.kind == wire::PTR && q.name == kind)
        })
        .collect();
    assert!(again.len() > 1);
    for sent in &again[1..] {
        assert!(!sent.message.answers.is_empty());
    }
    assert!(out
        .iter()
        .all(|o| o.message.questions.iter().all(|q| q.kind != wire::NSEC)));
}

/// Many forged senders fill the memory. The honest one is found again at the latest a
/// minute after they stop, not a day later.
#[test]
fn forged_senders_cannot_hide_others_for_long() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    let mut out = drain(&mut core, 1_000);
    for i in 0..6_000_u32 {
        let name = format!("false{i}");
        let from = SocketAddr::from(([10, 0, (i / 250) as u8, (i % 250) as u8], 5353));
        let now = 1_000 + u64::from(i) / 2;
        core.receive(LINK, from, offer(&name, false, 86_400), now, &mut out);
        if core.wake().is_some_and(|at| at <= now) {
            core.poll(now, &mut out);
        }
    }
    assert!(core.cache.len() <= 4_096);
    // The honest one answers whenever we ask for the list.
    let kind = service_name("_rtsp._tcp");
    let mut found_at = None;
    let mut asked = 0;
    while let Some(at) = core.wake().filter(|at| *at < 200_000) {
        let mut out = Vec::new();
        core.poll(at, &mut out);
        let lists = |o: &Outgoing| o.message.questions.iter().any(|q| q.name == kind);
        if out.iter().any(lists) {
            asked += 1;
            core.receive(
                LINK,
                neighbour(8, 5353),
                offer("honest", false, 4_500),
                at + 1,
                &mut out,
            );
        }
        if found_at.is_none() && core.found(browse).iter().any(|f| f.name == "honest") {
            found_at = Some(at);
        }
    }
    println!("found at {found_at:?} after {asked} questions");
    assert!(found_at.is_some_and(|at| at < 65_000));
    // Nobody stays longer than the RFC recommends.
    let last = core.cache.iter().map(|(_, c)| c.expires).max().unwrap();
    assert!(last <= 200_000 + 4_500_000);
}

#[test]
fn names_without_details_do_not_stop_the_questions_for_others() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let mut out = drain(&mut core, 1_000);
    let pointer = |name: &str| {
        let mut message = offer(name, false, 4_500);
        message.answers.truncate(1);
        message
    };
    for i in 0..400 {
        core.receive(
            LINK,
            neighbour(66, 5353),
            pointer(&format!("n{i}")),
            1_000,
            &mut out,
        );
    }
    core.receive(LINK, neighbour(8, 5353), pointer("honest"), 1_000, &mut out);
    let out = drain(&mut core, 30_000);
    let honest = service_name("_rtsp._tcp").under(&["honest"]);
    let asks = |o: &Outgoing| o.message.questions.iter().any(|q| q.name == honest);
    assert!(out.iter().any(asks));
    // What never gets an answer is not asked for without end.
    // 256 names of the false one, and the honest one, each without two records.
    assert_eq!(core.missing.len(), 2 * 257);
    // Then slowly, and only as long as somebody says that they exist.
    let mut count = 0;
    for minute in 1..80 {
        let slow = drain(&mut core, minute * 60_000);
        // One message a second, and now and then the question for the list, with the 257
        // names that are known in eight more.
        assert!(slow.len() <= 70, "{}", slow.len());
        count += slow
            .iter()
            .map(|o| o.message.questions.len())
            .sum::<usize>();
    }
    assert!(count <= 514 * 80, "{count}");
    let quiet = drain(&mut core, 9_000_000);
    let mut questions = quiet.iter().flat_map(|o| &o.message.questions);
    assert!(questions.all(|q| q.kind == wire::PTR));
}

/// Somebody who always asks just before us cannot silence our search.
#[test]
fn others_never_spare_us_two_questions_in_a_row() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let mut ours = 0;
    while let Some(at) = core.wake().filter(|at| *at < 600_000) {
        let query = ask(service_name("_rtsp._tcp"), wire::PTR);
        let mut out = Vec::new();
        core.receive(
            LINK,
            neighbour(9, 5353),
            query,
            at.saturating_sub(5),
            &mut out,
        );
        core.poll(at, &mut out);
        ours += out.len();
    }
    assert!((4..=6).contains(&ours), "{ours}");
}

/// Our own question comes back from the address that we send from, which need not be one
/// that we tell.
#[test]
fn our_own_question_is_not_that_of_somebody_else() {
    let v6 = Link { card: 1, v6: true };
    let from = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7);
    let mut card = place(1, 1);
    (card.v6, card.sources) = (true, vec![from.into()]);
    let mut core = Core::new("a".into(), 5);
    core.set_places(vec![card], 0, &mut Vec::new());
    core.browse("_rtsp._tcp", None, 0);
    let mut times = Vec::new();
    while let Some(at) = core.wake().filter(|at| *at < 10_000) {
        let mut out = Vec::new();
        core.poll(at, &mut out);
        for sent in out.iter().filter(|o| o.link == v6) {
            times.push(at);
            let back = SocketAddr::from((from, 5353));
            core.receive(v6, back, sent.message.clone(), at + 1, &mut Vec::new());
        }
    }
    assert_eq!(times.len(), 4, "{times:?}");
}

/// Section 6: also an announcement does not repeat what was said a moment ago. A change of
/// the details tells only those.
#[test]
fn announcements_do_not_repeat_what_was_just_said() {
    let mut lan = at_rest();
    let mut said: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut now = 10_000;
    for i in 0..40 {
        let mut out = Vec::new();
        let query = ask(service_name("_rtsp._tcp"), wire::PTR);
        lan.cores[0].receive(LINK, neighbour(9, 5353), query, now, &mut out);
        lan.cores[0].set_txt(1, vec![("n".into(), i.to_string())], now + 30);
        while let Some(at) = lan.cores[0].wake().filter(|at| *at < now + 450) {
            let at = at.max(now + 30);
            lan.cores[0].poll(at, &mut out);
            for record in out.drain(..).flat_map(|o| records(&[o])) {
                let key = identity(&record);
                let last = said.iter().rev().find(|(_, k)| *k == key);
                assert!(
                    last.is_none_or(|(before, _)| before + SECOND <= at),
                    "{record:?}"
                );
                said.push((at, key));
            }
        }
        now += 450;
    }
    let mut lan = at_rest();
    lan.cores[0].set_txt(1, vec![("n".into(), "1".into())], 20_000);
    let out = drain(&mut lan.cores[0], 30_000);
    assert_eq!(out.len(), 2);
    assert!(records(&out).iter().all(|r| matches!(r.data, Data::Txt(_))));
}

/// One asker with many questions does not take the place of all others.
#[test]
fn many_long_questions_do_not_silence_us() {
    let mut lan = at_rest();
    let mut query = ask(service_name("_rtsp._tcp"), wire::PTR);
    query.truncated = true;
    let mut out = Vec::new();
    for _ in 0..200 {
        lan.cores[0].receive(LINK, neighbour(66, 5353), query.clone(), 7_000, &mut out);
    }
    assert_eq!(lan.cores[0].waiting.len(), 1);
    for i in 0..250 {
        lan.cores[0].receive(LINK, neighbour(i, 5353), query.clone(), 7_000, &mut out);
    }
    assert!(lan.cores[0].waiting.len() <= MAX_WAITING + 1);
    lan.cores[0].poll(7_130, &mut out);
    assert_eq!(out.len(), 1, "the others get their answer without the wait");
}

#[test]
fn what_was_sent_is_not_remembered_for_ever() {
    let mut lan = at_rest();
    for i in 0..3_000_u64 {
        let now = 10_000 + i * 6_100;
        lan.cores[0].set_txt(1, vec![("n".into(), i.to_string())], now);
        drain(&mut lan.cores[0], now + 6_000);
    }
    assert!(lan.cores[0].sent.len() < 500, "{}", lan.cores[0].sent.len());
    assert!(lan.cores[0].said.len() < 50, "{}", lan.cores[0].said.len());
}

/// A service that points at itself must not keep itself alive.
#[test]
fn nothing_stays_after_the_last_search() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    let instance = service_name("_rtsp._tcp").under(&["x"]);
    let mut message = offer("x", false, 4_500);
    if let Data::Srv { target, .. } = &mut message.answers[1].data {
        *target = instance.clone();
    }
    core.receive(LINK, neighbour(8, 5353), message, 100, &mut Vec::new());
    drain(&mut core, 1_000);
    core.stop(browse);
    assert_eq!(core.cache.len(), 0);
    assert!(drain(&mut core, 100_000_000).is_empty());
}

#[test]
fn a_card_that_cannot_tell_anything_is_not_used() {
    let mut silent = place(1, 1);
    silent.v4 = false;
    let mut empty = place(2, 1);
    empty.addresses.clear();
    let mut core = Core::new("a".into(), 5);
    core.set_places(vec![silent, empty], 0, &mut Vec::new());
    core.advertise(service("x", 9), 0);
    assert!(drain(&mut core, 10_000).is_empty());
    assert_eq!(core.advertised(1), None);
}

/// Section 8.1 slows down after many conflicts at once, not after many in a year. And if a
/// name never gets free, that is said.
#[test]
fn rivals_are_counted_until_the_name_is_ours() {
    let mut core = core("a", 1, 5);
    core.advertise(service("x", 9), 0);
    let mut now = 5_000;
    drain(&mut core, now);
    for _ in 0..30 {
        let Some(name) = core.advertised(1) else {
            panic!("no name at {now}")
        };
        let foreign = |name: &str| {
            let mut message = offer(name, false, 120);
            message.answers.remove(0);
            message
        };
        core.receive(
            LINK,
            neighbour(66, 5353),
            foreign(&name),
            now,
            &mut Vec::new(),
        );
        drain(&mut core, now + 10);
        core.receive(
            LINK,
            neighbour(66, 5353),
            foreign(&name),
            now + 20,
            &mut Vec::new(),
        );
        now += 3_000;
        drain(&mut core, now);
        assert!(!core.disputed(1));
    }
    // Somebody greater claims it at each of our checks.
    let mut rival = Message::default();
    for i in 0..40 {
        core.set_places(vec![place(1, 1)], now, &mut Vec::new());
        now += 260;
        drain(&mut core, now);
        rival.authority = core.adverts[0].unique.clone();
        rival.authority[0].data = Data::Srv {
            priority: 9,
            weight: 9,
            port: 9 + i,
            target: Name::new(["z", "local"]),
        };
        rival.questions = vec![Question {
            name: core.adverts[0].instance.clone(),
            kind: wire::ANY,
            unicast: false,
        }];
        core.receive(
            LINK,
            neighbour(66, 5353),
            rival.clone(),
            now,
            &mut Vec::new(),
        );
    }
    assert_eq!((core.advertised(1), core.disputed(1)), (None, true));
    drain(&mut core, now + 10_000);
    assert!(core.advertised(1).is_some() && !core.disputed(1));
}

/// Hosts on one network where every message takes a while, and everybody also hears his own.
fn run_slowly(cores: &mut [(u8, Core)], delay: u64, from: u64, until: u64) {
    let mut on_the_way: Vec<(u64, u8, Message)> = Vec::new();
    let mut now = from;
    loop {
        let wakes = cores.iter().filter_map(|(_, c)| c.wake());
        let next = wakes.chain(on_the_way.iter().map(|m| m.0)).min();
        let Some(at) = next.filter(|at| *at <= until) else {
            return;
        };
        now = now.max(at);
        let arrived: Vec<_> = on_the_way.extract_if(.., |m| m.0 <= now).collect();
        for (last, core) in cores.iter_mut() {
            let mut out = Vec::new();
            for (_, from, message) in &arrived {
                core.receive(LINK, neighbour(*from, 5353), message.clone(), now, &mut out);
            }
            core.poll(now, &mut out);
            on_the_way.extend(out.into_iter().map(|o| (now + delay, *last, o.message)));
        }
    }
}

fn copy_of(last: u8, port: u16, seed: u64, now: u64) -> (u8, Core) {
    let mut core = Core::new("same".into(), seed);
    core.set_places(vec![place(1, last)], now, &mut Vec::new());
    core.advertise(service("Cassist", port), now);
    (last, core)
}

/// Two computers made from one image must both be found, whenever they start.
#[test]
fn copies_of_one_computer_get_different_names() {
    for seed in 1..60_u64 {
        for delay in [1, 5, 10] {
            for (other_port, later) in [(8444, 0), (8443, 0), (8443, 20_000), (8444, 20_000)] {
                let mut cores = vec![copy_of(1, 8443, seed * 1_000_003, 0)];
                run_slowly(&mut cores, delay, 0, later);
                cores.push(copy_of(2, other_port, seed * 7_000_009, later));
                run_slowly(&mut cores, delay, later, later + 60_000);
                let names: Vec<_> = cores.iter().map(|(_, c)| c.advertised(1)).collect();
                let hosts: Vec<_> = cores.iter().map(|(_, c)| c.host_name.text()).collect();
                let what = format!("seed {seed}, {delay} ms, {other_port} at {later}: {names:?}");
                assert!(names.iter().all(Option::is_some), "{what}");
                assert_ne!(hosts[0], hosts[1], "{what}");
                assert_ne!(names[0], names[1], "{what}");
                if later > 0 {
                    // Who was there first keeps the name.
                    assert_eq!(names[0].as_deref(), Some("Cassist"), "{what}");
                }
            }
        }
    }
}

/// One sender alone cannot make us ask much, and leaves room for others.
#[test]
fn each_sender_causes_only_some_questions() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let mut out = drain(&mut core, 1_000);
    out.clear();
    for i in 0..60_000_u64 {
        let now = 1_000 + i * 10;
        if i % 10 == 0 {
            let mut message = offer(&format!("n{i}"), false, 4_500);
            message.answers.truncate(1);
            core.receive(LINK, neighbour(66, 5353), message, now, &mut out);
        }
        if core.wake().is_some_and(|at| at <= now) {
            core.poll(now, &mut out);
        }
    }
    let questions: usize = out.iter().map(|o| o.message.questions.len()).sum();
    println!("{questions} questions in ten minutes");
    assert!(questions <= 600 * 20 + 20, "{questions}");
}

/// New details, and right after them a new card or a new name: there, everything must be
/// told, not only the details.
#[test]
fn everything_is_told_after_a_change_of_card_or_name() {
    for wait in [0, 500, 999, 3_000] {
        let has_all = |records: &[Record]| {
            let of = |kind| records.iter().any(|r| r.data.kind() == kind);
            of(wire::PTR) && of(wire::SRV) && of(wire::TXT) && of(wire::A)
        };
        let changed = || {
            let mut lan = at_rest();
            lan.cores[0].set_txt(1, vec![("n".into(), "1".into())], 10_000);
            drain(&mut lan.cores[0], 10_000 + wait);
            lan
        };
        let now = 10_000 + wait;
        let mut lan = changed();
        lan.cores[0].set_places(vec![place(1, 1), place(2, 2)], now, &mut Vec::new());
        let mut out = drain(&mut lan.cores[0], 20_000);
        out.retain(|o| o.link.card == 2 && o.message.response);
        assert!(has_all(&records(&out)), "card, {wait}");

        let mut lan = changed();
        let mut foreign = offer("x", false, 120);
        foreign.answers.remove(0);
        let core = &mut lan.cores[0];
        core.receive(
            LINK,
            neighbour(66, 5353),
            foreign.clone(),
            now,
            &mut Vec::new(),
        );
        drain(core, now + 10);
        core.receive(
            LINK,
            neighbour(66, 5353),
            foreign,
            now + 20,
            &mut Vec::new(),
        );
        let mut out = drain(core, 30_000);
        assert_eq!(core.advertised(1).as_deref(), Some("x (2)"));
        out.retain(|o| o.message.response);
        assert!(has_all(&records(&out)), "name, {wait}");
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stream {
    None,
    /// It only lost its sound when the network went.
    LostSound,
    /// The same, and it is asked to play when the network is back, or hears sound again.
    AskedToPlay,
    /// The same without a person: it keeps the last known address and tries it again, with
    /// pauses that double from 2 s up to 60 s. The first answer is the sign.
    TriesKnownAddress,
}

/// A switch restarts and no card notices. How long after its return a service is found
/// again, in seconds: with nothing else on the network, with somebody else who says
/// something three seconds later, and if a person opens the list.
fn back_after(away: u64, others: bool, person: bool, stream: Stream) -> u64 {
    let mut lan = Lan::new(&["a", "b"]);
    lan.cores[0].advertise(service("x", 9), 0);
    let browse = lan.cores[1].browse("_rtsp._tcp", None, 0);
    lan.run(10_000);
    assert_eq!(lan.cores[1].found(browse).len(), 1);
    if stream != Stream::None {
        lan.cores[1].need(1, "_rtsp._tcp", "x");
        // It loses its sound a second after the network.
        drain(&mut lan.cores[1], 11_000);
        lan.cores[1].look_for(1, 11_000);
    }
    // Meanwhile nothing arrives anywhere.
    let back = 10_000 + away * SECOND;
    for core in &mut lan.cores {
        drain(core, back);
    }
    lan.now = back;
    if stream == Stream::AskedToPlay {
        lan.cores[1].look_for(1, back);
    }
    if person {
        lan.cores[1].search_again(back);
    }
    let (mut try_at, mut pause) = (11_000, 2 * SECOND);
    while stream == Stream::TriesKnownAddress && try_at < back {
        try_at += pause;
        pause = (pause * 2).min(60 * SECOND);
    }
    let mut waited = 0;
    while lan.cores[1].found(browse).is_empty() {
        if stream == Stream::TriesKnownAddress && (try_at..try_at + SECOND).contains(&lan.now) {
            lan.cores[1].look_for(1, lan.now);
        }
        waited += 1;
        assert!(waited < 8_000, "away {away} s");
        if others && waited % 60 == 3 {
            let query = ask(service_name("_other._tcp"), wire::PTR);
            let core = &mut lan.cores[1];
            core.receive(LINK, neighbour(9, 5353), query, lan.now, &mut Vec::new());
        }
        lan.run(back + waited * SECOND);
    }
    waited
}

#[test]
fn services_come_back_after_the_network_was_away() {
    let mut worst = [(0, 0); 6];
    let mut away = 60;
    while away < 20_000 {
        let found = [
            back_after(away, false, false, Stream::None),
            back_after(away, true, false, Stream::None),
            back_after(away, false, true, Stream::None),
            back_after(away, false, false, Stream::LostSound),
            back_after(away, false, false, Stream::AskedToPlay),
            back_after(away, false, false, Stream::TriesKnownAddress),
        ];
        println!("away {away} s: alone, others, person, lost sound, asked to play, tries known address: {found:?}");
        for (worst, found) in worst.iter_mut().zip(found) {
            *worst = (*worst).max((found, away));
        }
        // Without any help, about as long again as it was away, and an hour at most.
        assert!(
            found[0] <= (away + 70).min(3_700),
            "alone: {found:?} after {away}"
        );
        // Somebody else is a sign only after five minutes of silence.
        assert!(
            away < 300 || found[1] <= 10,
            "others: {found:?} after {away}"
        );
        assert!(found[2] <= 2, "person: {found:?} after {away}");
        assert!(
            found[3] <= (away + 70).min(3_700),
            "lost sound: {found:?} after {away}"
        );
        // Its loss began a search when the service went missing, about two minutes after the
        // network. Within a minute of that, the next one has to wait.
        let waits = (100..200).contains(&away);
        assert!(
            found[4] <= if waits { 60 } else { 2 },
            "asked to play: {found:?} after {away}"
        );
        // The pause, and after an outage of about two minutes the limit of one search a minute.
        assert!(
            found[5] <= if waits { 120 } else { 62 },
            "known address: {found:?} after {away}"
        );
        away += if away < 320 { 7 } else { away / 4 };
    }
    println!("WORST (seconds, away): alone, others, person, lost sound, asked to play, tries known address: {worst:?}");
}

fn times_asked(
    core: &mut Core,
    name: &Name,
    until: u64,
    mut each: impl FnMut(&mut Core, u64),
) -> Vec<u64> {
    let mut times = Vec::new();
    let mut now = 0;
    while now < until {
        each(core, now);
        while let Some(at) = core.wake().filter(|at| *at < now + SECOND) {
            let mut out = Vec::new();
            core.poll(at, &mut out);
            if out
                .iter()
                .any(|o| o.message.questions.iter().any(|q| q.name == *name))
            {
                times.push(at);
            }
        }
        now += SECOND;
    }
    times
}

/// Section 5.2. Somebody repeats a name without its details, so it never ends.
#[test]
fn pauses_double_up_to_an_hour() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let name = service_name("_rtsp._tcp").under(&["x"]);
    let times = times_asked(&mut core, &name, 8 * HOUR, |core, now| {
        if now % (200 * SECOND) == 0 {
            let mut message = offer("x", false, 4_500);
            message.answers.truncate(1);
            core.receive(LINK, neighbour(8, 5353), message, now, &mut Vec::new());
        }
    });
    let pauses: Vec<_> = times.windows(2).map(|t| t[1] - t[0]).collect();
    println!("pauses {pauses:?}");
    assert!(pauses.len() > 12 && pauses[0] >= SECOND);
    for pair in pauses.windows(2) {
        assert!(pair[1] >= 2 * pair[0] || pair[1] >= HOUR, "{pauses:?}");
    }
}

/// Details that live for a second and are told again and again, and a search that others stop.
#[test]
fn details_that_come_and_go_do_not_begin_the_question_anew() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let name = service_name("_rtsp._tcp").under(&["x"]);
    let times = times_asked(&mut core, &name, 1_200 * SECOND, |core, now| {
        if now % (3 * SECOND) == 0 {
            let mut message = offer("x", false, 1);
            message.answers[0].ttl = 4_500;
            core.receive(LINK, neighbour(66, 5353), message, now, &mut Vec::new());
        }
        if now % (10 * SECOND) == 0 {
            let id = core.browse("_other._tcp", None, now);
            core.stop(id);
        }
    });
    println!("{} questions in 20 minutes", times.len());
    // At most a new beginning each minute, with its few short pauses.
    assert!(times.len() <= 20 * 8, "{}", times.len());
}

/// In a network where all is well, others never make us search anew.
#[test]
fn a_new_search_needs_a_reason() {
    let kind = service_name("_rtsp._tcp");
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let times = times_asked(&mut core, &kind, 6 * HOUR, |core, now| {
        // Every six minutes somebody says something, after a silence.
        if now % (360 * SECOND) == 0 {
            let message = offer("x", false, 4_500);
            core.receive(LINK, neighbour(8, 5353), message, now, &mut Vec::new());
        }
    });
    println!("asked {} times in six hours", times.len());
    // One search at the start, one after the first silence, and then hourly.
    assert!(times.len() <= 40, "{times:?}");

    // A person who opens the list again and again: one search a minute.
    let mut core = core_again();
    let mut began = 0;
    for i in 0..600_u64 {
        let now = 100_000 + i * SECOND;
        let before = core.began;
        core.search_again(now);
        core.poll(now, &mut Vec::new());
        began += usize::from(core.began != before);
    }
    assert!((9..=11).contains(&began), "{began}");
}

fn core_again() -> Core {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    core
}

/// A loose cable: out and in again every second, for two minutes.
#[test]
fn a_card_that_flaps_does_not_get_round_the_limit() {
    let kind = service_name("_rtsp._tcp");
    let mut core = core_again();
    drain(&mut core, 200_000);
    let (mut searches, mut questions, mut last_change) = (Vec::new(), 0, 0);
    for i in 0..300_u64 {
        let now = 200_000 + i * SECOND;
        let before = core.began;
        if i < 120 {
            let places = if i % 2 == 0 {
                Vec::new()
            } else {
                vec![place(1, 1)]
            };
            last_change = now;
            core.set_places(places, now, &mut Vec::new());
        }
        let mut out = Vec::new();
        while let Some(at) = core.wake().filter(|at| *at < now + SECOND) {
            core.poll(at.max(now), &mut out);
        }
        let asks = |o: &Outgoing| o.message.questions.iter().any(|q| q.name == kind);
        questions += out.iter().filter(|o| asks(o)).count();
        if core.began != before {
            searches.extend(core.began);
        }
    }
    println!("flapping: searches at {searches:?}, {questions} questions");
    // The cable is in again after one second, and that search begins at once.
    assert_eq!(searches[0], 201_000);
    assert!(
        searches.windows(2).all(|s| s[1] - s[0] >= AGAIN_MS),
        "{searches:?}"
    );
    assert!(searches.len() <= 4 && questions <= 4 * 8, "{questions}");
    let after = searches.last().unwrap();
    assert!(
        (last_change..=last_change + AGAIN_MS).contains(after),
        "{searches:?}"
    );
}

/// An address that comes a moment after the start does not have to wait.
#[test]
fn the_first_change_after_the_start_begins_at_once() {
    let mut core = core_again();
    drain(&mut core, 2_000);
    core.set_places(vec![place(1, 1), place(2, 2)], 2_000, &mut Vec::new());
    assert_eq!(core.began, Some(2_000));
    core.set_places(vec![place(1, 1), place(2, 3)], 3_000, &mut Vec::new());
    assert_eq!((core.began, core.again_at), (Some(2_000), Some(62_000)));
    // A card that only goes is no reason.
    core.set_places(vec![place(1, 1)], 200_000, &mut Vec::new());
    assert_eq!(core.began, Some(2_000));
}

/// Two minutes of the flood below, for every run of the tests.
#[test]
fn a_flood_makes_us_send_only_so_much() {
    flood(120, false, 3);
}

/// The whole ten minutes take about a minute of computing.
#[test]
#[ignore = "takes a minute"]
fn a_flood_for_ten_minutes_makes_us_send_only_so_much() {
    for (whole, kinds) in [(true, 1), (false, 1), (false, 3)] {
        flood(600, whole, kinds);
    }
}

/// Somebody forges false services, 50 a second, each from another address, so that the memory
/// is full all the time. That decides when we search anew, not how often, and all that we send
/// has a limit.
fn flood(seconds: u64, whole: bool, kinds: usize) {
    let mut core = core("a", 1, 5);
    for kind in ["_rtsp._tcp", "_one._tcp", "_two._tcp"].iter().take(kinds) {
        core.browse(kind, None, 0);
    }
    let (mut packets, mut bytes, mut questions, mut heard) = (0, 0, 0, 0);
    let (mut searches, mut busiest) = (Vec::new(), 0);
    for second in 0..seconds {
        let mut out = Vec::new();
        for i in 0..50_u64 {
            let (n, now) = (second * 50 + i, second * SECOND + i * 20);
            let from = SocketAddr::from(([10, (n >> 16) as u8, (n >> 8) as u8, n as u8], 5353));
            let mut message = offer(&format!("false{n}"), false, 4_500);
            if !whole {
                message.answers.truncate(1);
            }
            heard += message.write().len();
            let before = core.began;
            core.receive(LINK, from, message, now, &mut out);
            while let Some(at) = core.wake().filter(|at| *at <= now) {
                core.poll(at.max(now), &mut out);
            }
            if core.began != before {
                searches.extend(core.began);
            }
        }
        busiest = busiest.max(out.len());
        packets += out.len();
        bytes += out.iter().map(|o| o.message.write().len()).sum::<usize>();
        questions += out.iter().map(|o| o.message.questions.len()).sum::<usize>();
    }
    println!(
            "FLOOD whole {whole}, {kinds} searches, {seconds} s: heard {} packets, {heard} bytes; sent \
             {packets} packets, {bytes} bytes, {questions} questions, at most {busiest} packets \
             in a second; new searches {}",
            seconds * 50, searches.len());
    let minutes = seconds as usize / 60;
    // All reasons and all services together: one a minute.
    assert!(searches.len() <= minutes + 1, "{searches:?}");
    assert!(
        searches.windows(2).all(|s| s[1] - s[0] >= AGAIN_MS),
        "{searches:?}"
    );
    // At most 100 about records soon over and 100 about missing ones a second.
    let most = seconds as usize * 2 * MAX_ASKED + (minutes + 1) * 8 * kinds;
    assert!(questions <= most, "{questions}");
    assert!(core.cache.len() <= 4_096);
    // Not more than we hear, whether all details come along or none.
    assert!(bytes <= heard * 2, "{bytes} for {heard}");
}

/// While somebody floods us, also from the address of the honest one, a service that is
/// in use stays and is refreshed. One that nobody uses may have to go. That something was left
/// out is said.
#[test]
fn a_needed_service_stays_under_a_flood() {
    for same_sender in [false, true] {
        let mut core = core("a", 1, 5);
        let browse = core.browse("_rtsp._tcp", None, 0);
        core.need(1, "_rtsp._tcp", "Used");
        core.connected(1, SocketAddr::from(([192, 0, 2, 8], 1)));
        let kind = service_name("_rtsp._tcp");
        let honest = |name: &str| {
            let mut message = offer(name, false, 4_500);
            // As the RFC recommends: 120 s for the server and the address.
            (message.answers[1].ttl, message.answers[3].ttl) = (120, 120);
            message
        };
        let answers = |core: &mut Core, out: &[Outgoing], now: u64, names: &[&str]| {
            for name in names {
                let (instance, host) = (kind.under(&[name]), Name::new([name, "local"]));
                let mut asked = out.iter().flat_map(|o| &o.message.questions);
                if asked.any(|q| q.name == instance || q.name == host) {
                    core.receive(LINK, neighbour(8, 5353), honest(name), now, &mut Vec::new());
                }
            }
        };
        core.receive(
            LINK,
            neighbour(8, 5353),
            honest("Used"),
            100,
            &mut Vec::new(),
        );
        core.receive(
            LINK,
            neighbour(8, 5353),
            honest("Unused"),
            100,
            &mut Vec::new(),
        );
        assert_eq!(core.left_out(), None);
        let (mut unused_gone, mut checked) = (false, 0);
        for n in 0..9_000_u64 {
            let now = 1_000 + n * 20;
            let false_one = offer(&format!("false{n}"), false, 4_500);
            let from = if same_sender {
                neighbour(8, 5353)
            } else {
                SocketAddr::from(([10, 0, (n >> 8) as u8, n as u8], 5353))
            };
            core.receive(LINK, from, false_one, now, &mut Vec::new());
            while let Some(at) = core.wake().filter(|at| *at <= now) {
                let mut out = Vec::new();
                core.poll(at.max(now), &mut out);
                let known = &["Used"];
                answers(&mut core, &out, now, known);
            }
            if n % 250 == 249 {
                let found = core.found(browse);
                let has = |name: &str| found.iter().any(|f| f.name == name);
                assert!(has("Used"), "{n}, same sender {same_sender}");
                unused_gone |= !has("Unused");
                checked += 1;
            }
        }
        assert_eq!(checked, 36);
        assert!(core.left_out().is_some());
        assert!(unused_gone, "the flood was too small to prove anything");
        // Nothing stays needed for ever.
        core.release(1);
        assert!(!core.cache.is_in_use(1, &kind.under(&["Used"])));
    }
}

/// The name of a needed service is no way to fill the memory.
#[test]
fn false_details_of_a_needed_service_have_a_limit() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    core.need(1, "_rtsp._tcp", "Used");
    for i in 0..6_000_u32 {
        let mut message = offer("Used", false, 4_500);
        let host = Name::new([format!("host{}", i / 40).as_str(), "local"]);
        message.answers[1].flush = false;
        if let Data::Srv { target, .. } = &mut message.answers[1].data {
            *target = host.clone();
        }
        message.answers[2].flush = false;
        message.answers[2].data = Data::Txt(vec![i.to_string().into_bytes()]);
        message.answers[3] = Record {
            name: host,
            flush: false,
            ttl: 120,
            data: Data::A(i.into()),
        };
        core.receive(LINK, neighbour(66, 5353), message, 100, &mut Vec::new());
    }
    println!("{} records", core.cache.len());
    // Those of one sender, and what goes beyond for each of the names.
    assert!(
        core.cache.len() <= 1_024 + 16 + 16 * 16,
        "{}",
        core.cache.len()
    );
}

/// Many server records under one name, each with a host of its own.
fn many_servers(name: &str, from: u32, count: u32, ttl: u32) -> Message {
    let instance = service_name("_rtsp._tcp").under(&[name]);
    let server = |i: u32| Record {
        name: instance.clone(),
        flush: false,
        ttl,
        data: Data::Srv {
            priority: 0,
            weight: 0,
            port: 1,
            target: Name::new([format!("h{i}").as_str(), "local"]),
        },
    };
    Message {
        response: true,
        answers: (from..from + count).map(server).collect(),
        ..Message::default()
    }
}

/// Names are public: that of a needed service must not shut out all others.
#[test]
fn the_name_of_a_needed_service_does_not_hide_others() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    core.need(1, "_rtsp._tcp", "Used");
    core.connected(1, SocketAddr::from(([192, 0, 2, 8], 1)));
    let mut out = Vec::new();
    core.receive(
        LINK,
        neighbour(9, 5353),
        offer("Used", false, 4_500),
        500,
        &mut out,
    );
    for sender in 0..5_u8 {
        for part in 0..5 {
            let false_ones =
                many_servers("Used", u32::from(sender) * 5_000 + part * 300, 300, 4_500);
            core.receive(
                LINK,
                neighbour(60 + sender, 5353),
                false_ones,
                500,
                &mut out,
            );
        }
    }
    for i in 0..20_u8 {
        let honest = offer(&format!("honest{i}"), false, 4_500);
        core.receive(LINK, neighbour(100 + i, 5353), honest, 60_000, &mut out);
    }
    assert_eq!(core.found(browse).len(), 21);
    assert!(core.cache.len() < 200, "{}", core.cache.len());
    assert!(core.left_out().is_some());
}

/// Nor may it lift the limit on what we ask.
#[test]
fn the_name_of_a_needed_service_does_not_make_us_ask_without_limit() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    core.need(1, "_rtsp._tcp", "Used");
    core.connected(1, SocketAddr::from(([192, 0, 2, 8], 1)));
    core.receive(
        LINK,
        neighbour(9, 5353),
        offer("Used", false, 4_500),
        500,
        &mut Vec::new(),
    );
    let (mut most, mut all) = (0, 0);
    for second in 1..=60_u64 {
        for part in 0..3 {
            let from = (second as u32 * 3 + part) * 300;
            let message = many_servers("Used", from, 300, 1);
            core.receive(
                LINK,
                neighbour(66, 5353),
                message,
                second * SECOND,
                &mut Vec::new(),
            );
        }
        let out = drain(&mut core, second * SECOND + 999);
        let asked: usize = out.iter().map(|o| o.message.questions.len()).sum();
        most = most.max(asked);
        all += asked;
    }
    println!("NEEDED name under attack: at most {most} questions in a second, {all} in a minute");
    assert!(most <= 2 * MAX_ASKED && all <= 2_000, "{most} {all}");
}

/// The usual case: nothing works, a person opens the list, and later the network is back.
#[test]
fn a_search_during_an_outage_does_not_spoil_the_one_afterwards() {
    for (away, person) in [(1_800, 1_000), (7_200, 6_000), (20_000, 5_000)] {
        for stream in [false, true] {
            let mut lan = Lan::new(&["a", "b"]);
            lan.cores[0].advertise(service("x", 9), 0);
            let browse = lan.cores[1].browse("_rtsp._tcp", None, 0);
            lan.run(10_000);
            let (asks, back) = (10_000 + person * SECOND, 10_000 + away * SECOND);
            drain(&mut lan.cores[1], asks);
            if stream {
                lan.cores[1].need(1, "_rtsp._tcp", "x");
                lan.cores[1].look_for(1, asks);
            } else {
                lan.cores[1].search_again(asks);
            }
            for core in &mut lan.cores {
                drain(core, back);
            }
            lan.now = back;
            let query = ask(service_name("_other._tcp"), wire::PTR);
            lan.cores[1].receive(LINK, neighbour(9, 5353), query, back, &mut Vec::new());
            lan.run(back + 3_000);
            let found = lan.cores[1].found(browse).len();
            assert_eq!(
                found, 1,
                "away {away} s, search after {person} s, stream {stream}"
            );
        }
    }
}

/// Without its details (TXT) a service is not in the list, so that is missing too.
#[test]
fn missing_details_are_a_reason_to_look() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    core.need(1, "_rtsp._tcp", "x");
    let mut message = offer("x", false, 4_500);
    message.answers.remove(2);
    core.receive(LINK, neighbour(8, 5353), message, 500, &mut Vec::new());
    drain(&mut core, 200_000);
    assert!(core.found(browse).is_empty());
    core.look_for(1, 200_000);
    assert_eq!(core.began, Some(200_000));
}

/// Anybody can say a name. Only the address that answered the stream makes a service one that
/// stays, comes first and cannot be replaced.
#[test]
fn a_name_alone_protects_nothing() {
    let used = SocketAddr::from(([192, 0, 2, 8], 1));
    for connected in [false, true] {
        let mut core = core("a", 1, 5);
        let browse = core.browse("_rtsp._tcp", None, 0);
        core.need(1, "_rtsp._tcp", "Used");
        core.receive(
            LINK,
            neighbour(8, 5353),
            offer("Used", false, 4_500),
            100,
            &mut Vec::new(),
        );
        if connected {
            core.connected(1, used);
        }
        let instance = service_name("_rtsp._tcp").under(&["Used"]);
        assert_eq!(core.cache.is_in_use(1, &instance), connected);
        // A false one with an address of its own and a better place than the real one.
        let mut false_one = many_servers("Used", 0, 1, 4_500);
        for record in &mut false_one.answers {
            if let Data::Srv { weight, port, .. } = &mut record.data {
                (*weight, *port) = (60_000, 666);
            }
        }
        false_one.answers.push(Record {
            name: Name::new(["h0", "local"]),
            flush: false,
            ttl: 4_500,
            data: Data::A(Ipv4Addr::new(192, 0, 2, 66)),
        });
        core.receive(LINK, neighbour(66, 5353), false_one, 200, &mut Vec::new());
        let found = core.found(browse);
        assert_eq!(found[0].port == 1, connected, "{found:?}");
        // The false one is not protected by it either.
        let host = Name::new(["h0", "local"]);
        assert!(!core.cache.is_in_use(1, &host));
    }
}

/// Every honest device has two places under its name: its server and its details.
#[test]
fn many_forged_senders_do_not_take_the_place_of_the_one_in_use() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    core.need(1, "_rtsp._tcp", "Used");
    let honest = offer("Used", false, 4_500);
    core.receive(LINK, neighbour(8, 5353), honest, 100, &mut Vec::new());
    core.connected(1, SocketAddr::from(([192, 0, 2, 8], 1)));
    let before = core.found(browse);
    assert_eq!(before.len(), 1);
    for i in 0..30_u8 {
        let false_one = many_servers("Used", i.into(), 1, 4_500);
        let from = neighbour(60 + i, 5353);
        core.receive(LINK, from, false_one, 200, &mut Vec::new());
        assert_eq!(core.found(browse), before, "after {i}");
    }
}

/// Somebody can add addresses to any computer. The one that answered comes first.
#[test]
fn the_connected_address_comes_first() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    core.need(1, "_rtsp._tcp", "x");
    let mut message = offer("x", false, 4_500);
    let host = message.answers[3].clone();
    for last in [3, 77] {
        message.answers.push(Record {
            data: Data::A(Ipv4Addr::new(192, 0, 2, last)),
            ..host.clone()
        });
    }
    core.receive(LINK, neighbour(8, 5353), message, 100, &mut Vec::new());
    let last = |core: &Core| {
        let found = core.found(browse).remove(0);
        let addresses = found.addresses.into_iter();
        let last = addresses.map(|ip| match ip {
            IpAddr::V4(ip) => ip.octets()[3],
            IpAddr::V6(_) => 0,
        });
        last.collect::<Vec<_>>()
    };
    assert_eq!(last(&core), [3, 8, 77]);
    core.connected(1, SocketAddr::from(([192, 0, 2, 8], 1)));
    assert_eq!(last(&core), [8, 3, 77]);
}

/// Whoever follows the list is told only when `revision` changes. That a stream ended can
/// change which address comes first, and nothing else would say so for a long time.
#[test]
fn the_list_is_told_anew_when_a_connected_stream_ends() {
    let mut core = core("a", 1, 5);
    let browse = core.browse("_rtsp._tcp", None, 0);
    let mut message = offer("x", false, 4_500);
    let second = Record {
        data: Data::A(Ipv4Addr::new(192, 0, 2, 77)),
        ..message.answers[3].clone()
    };
    message.answers.push(second);
    core.receive(LINK, neighbour(8, 5353), message, 100, &mut Vec::new());
    let at = |last: u8| SocketAddr::from(([192, 0, 2, last], 1));
    for (id, last) in [(1, 77), (2, 8), (3, 8)] {
        core.need(id, "_rtsp._tcp", "x");
        if id < 3 {
            core.connected(id, at(last));
        }
    }
    drain(&mut core, 5_000);
    let first = |core: &Core| core.found(browse)[0].addresses[0];
    assert_eq!(first(&core), at(77).ip());
    // The third one was never connected, so its end changes nothing.
    for (id, is_news, comes_first) in [(3, false, 77), (1, true, 8), (2, true, 8)] {
        let before = core.revision();
        core.release(id);
        let mut out = Vec::new();
        core.poll(5_000, &mut out);
        assert_eq!(core.revision() != before, is_news, "end of {id}");
        assert_eq!(first(&core), at(comes_first).ip(), "end of {id}");
        assert!(out.is_empty(), "no message because of it");
    }
}

/// Two streams have the same service from two computers, such as one that took over.
#[test]
fn each_connected_address_protects_its_computer() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let mut message = many_servers("x", 0, 2, 4_500);
    message
        .answers
        .splice(..0, offer("x", false, 4_500).answers);
    for i in 0..2_u8 {
        message.answers.push(Record {
            name: Name::new([format!("h{i}").as_str(), "local"]),
            flush: false,
            ttl: 4_500,
            data: Data::A(Ipv4Addr::new(192, 0, 2, 20 + i)),
        });
    }
    core.receive(LINK, neighbour(8, 5353), message, 100, &mut Vec::new());
    for i in 0..2_u8 {
        core.need(i.into(), "_rtsp._tcp", "x");
        core.connected(i.into(), SocketAddr::from(([192, 0, 2, 20 + i], 1)));
    }
    for host in ["h0", "h1"] {
        assert!(
            core.cache.is_in_use(1, &Name::new([host, "local"])),
            "{host}"
        );
    }
}

/// The false one must not hide that the real one is lost.
#[test]
fn a_false_service_does_not_hide_that_ours_is_lost() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    core.need(1, "_rtsp._tcp", "x");
    core.connected(1, SocketAddr::from(([192, 0, 2, 77], 554)));
    core.receive(
        LINK,
        neighbour(66, 5353),
        offer("x", false, 4_500),
        100,
        &mut Vec::new(),
    );
    drain(&mut core, 200_000);
    core.look_for(1, 200_000);
    assert_eq!(core.began, Some(200_000));
}

/// One card is dead, and on the other one neighbours go on talking. A person who searches in
/// the meantime must not use up the reason for the dead one.
#[test]
fn an_outage_on_one_of_two_cards_keeps_its_reason() {
    let mut ours = Core::new("b".into(), 7);
    ours.set_places(vec![place(1, 2), place(2, 3)], 0, &mut Vec::new());
    let browse = ours.browse("_rtsp._tcp", None, 0);
    let mut other = core("a", 1, 5);
    other.advertise(service("x", 9), 0);
    drain(&mut other, 5_000);
    let second = Link { card: 2, v6: false };
    let answer = |ours: &mut Core, other: &mut Core, now: u64, out: Vec<Outgoing>| {
        for sent in out.into_iter().filter(|o| o.link.card == 1) {
            let mut back = Vec::new();
            other.receive(LINK, neighbour(2, 5353), sent.message, now, &mut back);
            back.extend(drain(other, now + 200));
            for o in back {
                ours.receive(
                    LINK,
                    neighbour(1, 5353),
                    o.message,
                    now + 200,
                    &mut Vec::new(),
                );
            }
        }
    };
    let (away, back) = (10_000, 7_210_000);
    let mut found_at = None;
    let mut now = 0;
    while now < back + 120_000 {
        now += SECOND;
        if now % 30_000 == 0 {
            let chat = ask(service_name("_other._tcp"), wire::PTR);
            ours.receive(
                second,
                neighbour(9, 5353),
                chat.clone(),
                now,
                &mut Vec::new(),
            );
            if now > back {
                ours.receive(LINK, neighbour(9, 5353), chat, now, &mut Vec::new());
            }
        }
        if now == 6_000_000 {
            ours.search_again(now);
        }
        let out = drain(&mut ours, now);
        if !(away..back).contains(&now) {
            answer(&mut ours, &mut other, now, out);
        }
        if now == away {
            assert_eq!(ours.found(browse).len(), 1);
        }
        if now > back && found_at.is_none() && !ours.found(browse).is_empty() {
            found_at = Some((now - back) / SECOND);
        }
    }
    println!("one card dead, search meanwhile: found again after {found_at:?} s");
    assert!(found_at.is_some_and(|s| s <= 65), "{found_at:?}");
}

/// The places under a name are shared: one sender cannot keep them all, neither from an honest
/// device that changes its port, nor from the one that a stream uses.
#[test]
fn an_honest_change_gets_in_among_false_ones() {
    // The honest one says it every 20 s. The false ones come each second and never stop, also
    // with the address of the honest one as their sender.
    for false_sender in [66, 8] {
        let mut core = core("a", 1, 5);
        let browse = core.browse("_rtsp._tcp", None, 0);
        let mut old = Vec::new();
        core.receive(
            LINK,
            neighbour(8, 5353),
            offer("x", false, 4_500),
            100,
            &mut old,
        );
        let false_ones = many_servers("x", 0, 40, 120);
        core.receive(
            LINK,
            neighbour(false_sender, 5353),
            false_ones.clone(),
            200,
            &mut old,
        );
        let mut changed = offer("x", false, 4_500);
        if let Data::Srv { port, .. } = &mut changed.answers[1].data {
            *port = 77;
        }
        let mut seen = None;
        for second in 5..300_u64 {
            let now = second * SECOND;
            let from = neighbour(false_sender, 5353);
            core.receive(LINK, from, false_ones.clone(), now, &mut old);
            if second % 20 == 0 {
                core.receive(LINK, neighbour(8, 5353), changed.clone(), now, &mut old);
            }
            drain(&mut core, now + 900);
            if seen.is_none() && core.found(browse).iter().any(|f| f.port == 77) {
                seen = Some(second);
            }
        }
        println!("false ones from .{false_sender}: the new port is in the list after {seen:?} s");
        // Who forges the honest sender can keep his places. A stream goes on by its address.
        assert!(
            false_sender == 8 || seen.is_some_and(|s| s <= 40),
            "{seen:?}"
        );
    }
}

/// Counts are right whatever is dropped and shared.
#[test]
fn a_name_keeps_only_its_places() {
    let mut core = core("a", 1, 5);
    core.browse("_rtsp._tcp", None, 0);
    let mut out = Vec::new();
    core.receive(
        LINK,
        neighbour(8, 5353),
        offer("x", false, 4_500),
        100,
        &mut out,
    );
    for i in 0..60_u8 {
        let part = many_servers("x", u32::from(i) * 7, 7, 4_500);
        core.receive(LINK, neighbour(100 + i % 9, 5353), part, 200, &mut out);
        let instance = service_name("_rtsp._tcp").under(&["x"]);
        assert!(core.cache.get(1, &instance).len() <= 16);
    }
    assert!(core.cache.len() <= 1 + 16 + 1, "{}", core.cache.len());
    // Everything ends, and nothing is left behind in the counts.
    drain(&mut core, 5_000 * SECOND);
    assert_eq!(core.cache.len(), 0);
}
