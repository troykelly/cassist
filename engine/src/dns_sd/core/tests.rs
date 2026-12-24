use super::*;

/// Several hosts on one network without loss or delay.
struct Lan {
    cores: Vec<Core>,
    now: u64,
    messages: usize,
}

impl Lan {
    fn new(hosts: &[&str]) -> Self {
        let cores = hosts.iter().enumerate().map(|(i, host)| {
            let address = Ipv4Addr::new(192, 0, 2, i as u8 + 1);
            Core::new((*host).into(), vec![address], 77 + i as u64 * 1_000)
        });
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
            let source = SocketAddr::from(([192, 0, 2, from as u8 + 1], super::super::PORT));
            for to in 0..self.cores.len() {
                let address = SocketAddr::from(([192, 0, 2, to as u8 + 1], super::super::PORT));
                if sent.to != To::Group && sent.to != To::One(address) {
                    continue;
                }
                let mut out = Vec::new();
                let message = Message::read(&bytes).unwrap();
                self.cores[to].receive(0, source, message, self.now, &mut out);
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
fn stays_while_the_host_answers_and_goes_when_it_does_not() {
    let mut lan = Lan::new(&["a", "b"]);
    lan.cores[0].advertise(service("x", 1), 0);
    let browse = lan.cores[1].browse("_rtsp._tcp", None, 0);
    lan.run(24 * HOUR);
    assert_eq!(lan.cores[1].found(browse).len(), 1);
    // Few messages in a whole day: only the 120 s records are renewed often.
    assert!(lan.messages < 4_000, "{}", lan.messages);
    // The host is unplugged without a goodbye.
    lan.cores[0] = Core::new("c".into(), vec![Ipv4Addr::new(192, 0, 2, 1)], 5);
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
    assert_ne!(lan.cores[0].host_name(), lan.cores[1].host_name());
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
    lan.cores[0].receive(0, from, query.clone(), 3_000, &mut out);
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
        claim: Claim::new(0),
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
        lan.cores[0].receive(0, from, message, now, &mut out);
        lan.cores[0].poll(now, &mut out);
        sent += out.len();
        assert!(lan.cores[0].missing.len() <= MAX_MISSING);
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
        lan.cores[0].receive(0, from, query.clone(), now, &mut out);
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
    lan.cores[0].receive(0, neighbour(7, 5353), foreign, 5_000, &mut out);
    let other = ask(service_name("_other._tcp"), wire::PTR);
    lan.cores[0].receive(0, neighbour(7, 5353), other, 5_000, &mut out);
    assert!(out.is_empty());
    assert_eq!(lan.cores[0].wake(), None);
}

#[test]
fn unicast_answers_are_few() {
    let mut lan = at_rest();
    let mut query = ask(service_name("_rtsp._tcp"), wire::PTR);
    let mut out = Vec::new();
    for i in 0..1_000 {
        let from = neighbour(9, 10_000 + i);
        lan.cores[0].receive(0, from, query.clone(), 5_000, &mut out);
    }
    assert!((1..=20).contains(&out.len()), "{}", out.len());
    // Who only wishes for unicast is answered in the group, so nobody can forge the way.
    let mut out = Vec::new();
    query.questions[0].unicast = true;
    let far = SocketAddr::from(([198, 51, 100, 1], 5353));
    lan.cores[0].receive(0, far, query, 9_000, &mut out);
    lan.cores[0].poll(9_200, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].to, To::Group);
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
        lan.cores[0].receive(0, neighbour(9, 5353), probe.clone(), 7_000 + i, &mut out);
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
        lan.cores[0].receive(0, neighbour(9, 5353), query, 7_000, &mut out);
        lan.cores[0].poll(7_200, &mut out);
        assert_eq!(out.len(), 1);
        let answer = &out[0].message.answers[0];
        assert_eq!((answer.data.kind(), &answer.name), (47, &name));
        assert!(answer.data.bytes().ends_with(types));
    }
    // Of names that are not ours, we know nothing.
    let mut out = Vec::new();
    let query = ask(Name::new(["b", "local"]), wire::AAAA);
    lan.cores[0].receive(0, neighbour(9, 5353), query, 7_000, &mut out);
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
        lan.cores[0].receive(0, from, query.clone(), at, &mut out);
        lan.cores[0].poll(at + 200, &mut out);
        assert!(out.is_empty());
        lan.cores[0].receive(0, from, known(ttl), at + 200, &mut out);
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
        lan.cores[0].receive(0, neighbour(9, 5353), query, 7_000, &mut out);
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
        lan.cores[0].receive(0, neighbour(66, 5353), message, 100, &mut out);
    }
    lan.cores[0].receive(0, neighbour(8, 5353), offer("honest"), 100, &mut out);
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
