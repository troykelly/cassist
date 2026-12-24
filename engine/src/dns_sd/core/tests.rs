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
    lan.cores[0].withdraw(advert, &mut out);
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
    assert!(lan.cores[1].cache.is_empty());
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
    assert!(lan.cores[0].cache.len() <= MAX_CACHE);
    assert!(sent < 3_000, "{sent}");
    // Its own name is still there, or has a number after a conflict.
    assert!(lan.cores[0].found(browse).len() < MAX_CACHE);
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
