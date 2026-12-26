// SPDX-License-Identifier: Apache-2.0
//! An endpoint on the loopback, with str0m as the other side too. The same with a browser
//! and with GStreamer is in `tools/webrtc-lab`.
use super::*;
use crate::io::{Block, Clock, Line, Moment, Read, Samples, SamplesMut};
use serde_json::json;
use std::{
    io::{Read as _, Write as _},
    net::TcpStream,
};
use str0m::{
    config::DtlsVersion,
    crypto::dtls::{DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, ProtocolVersion},
    media::Direction,
};

const TOKEN: &str = "a-token-only-for-tests";
/// At the end of a packet, it stands for a fault in the session of its sender.
pub(super) const FAULT: &[u8] = b"fault, please";
/// The same, but as if nothing left for its sender any more.
pub(super) const STALL: &[u8] = b"stall, please";

fn settings() -> Value {
    json!({"listen": "127.0.0.1", "token": TOKEN})
}

fn address(control: &dyn Control) -> SocketAddr {
    let port = control.settings()["port"].as_u64().unwrap() as u16;
    ([127, 0, 0, 1], port).into()
}

fn ask(to: SocketAddr, method: &str, path: &str, fields: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(to).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n{fields}\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

fn field<'a>(reply: &'a str, name: &str) -> &'a str {
    reply
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
        .unwrap()
}

fn offer_fields() -> String {
    format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/sdp\r\n")
}

fn wait(what: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !what() {
        assert!(Instant::now() < end, "waited too long");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The other side: str0m on a socket.
struct Client {
    rtc: Rtc,
    udp: UdpSocket,
    mid: Mid,
    session: String,
    got: Vec<str0m::media::MediaData>,
    closed: bool,
    /// Loses every fifth packet of sound.
    loses: bool,
    /// So many it lost.
    lost: u64,
    /// Sends no sound at the moment.
    drops: bool,
    /// Keeps its last question of ICE here, if there is a place for it.
    records: Option<Vec<u8>>,
}

impl Client {
    fn new(to: SocketAddr, role: Role) -> Self {
        Self::with(to, role, false)
    }

    fn with(to: SocketAddr, role: Role, video: bool) -> Self {
        Self::changed(to, role, video, None, |offer| offer)
    }

    /// With another certificate, or with something wrong in its offer.
    fn changed(
        to: SocketAddr,
        role: Role,
        video: bool,
        certificate: Option<DtlsCert>,
        change_offer: impl FnOnce(String) -> String,
    ) -> Self {
        let made = (certificate, crypto::provider());
        Self::made(to, role, video, made, change_offer)
    }

    fn made(
        to: SocketAddr,
        role: Role,
        video: bool,
        made: (Option<DtlsCert>, CryptoProvider),
        change_offer: impl FnOnce(String) -> String,
    ) -> Self {
        Self::answered(to, role, video, made, |offer| {
            let offer = change_offer(offer);
            ask(to, "POST", role.path(), &offer_fields(), &offer)
        })
    }

    /// With an answer from anywhere.
    fn answered(
        to: SocketAddr,
        role: Role,
        video: bool,
        (certificate, provider): (Option<DtlsCert>, CryptoProvider),
        answer: impl FnOnce(String) -> String,
    ) -> Self {
        let udp = UdpSocket::bind((to.ip(), 0)).unwrap();
        let mut configuration = RtcConfig::new()
            .set_crypto_provider(Arc::new(provider))
            .set_rtcp_report_interval_audio(Duration::from_millis(500));
        if let Some(certificate) = certificate {
            configuration = configuration.set_dtls_cert(certificate);
        }
        let mut rtc = configuration.build(Instant::now());
        rtc.add_local_candidate(Candidate::host(udp.local_addr().unwrap(), "udp").unwrap());
        let direction = match role {
            Role::Whip => Direction::SendOnly,
            Role::Whep => Direction::RecvOnly,
        };
        let mut change = rtc.sdp_api();
        if video {
            change.add_media(MediaKind::Video, direction, None, None, None);
        }
        let mid = change.add_media(MediaKind::Audio, direction, None, None, None);
        let (offer, pending) = change.apply().unwrap();
        let reply = answer(offer.to_sdp_string());
        assert!(reply.starts_with("HTTP/1.1 201 "), "{reply}");
        let body = reply.split_once("\r\n\r\n").unwrap().1;
        let answer = str0m::change::SdpAnswer::from_sdp_string(body).unwrap();
        rtc.sdp_api().accept_answer(pending, answer).unwrap();
        Self {
            rtc,
            udp,
            mid,
            session: field(&reply, "Location").into(),
            got: Vec::new(),
            closed: false,
            loses: false,
            lost: 0,
            drops: false,
            records: None,
        }
    }

    fn turn(&mut self) {
        let due = loop {
            match self.rtc.poll_output().unwrap() {
                Out::Timeout(due) => break due,
                Out::Transmit(packet) if self.drops && packet.contents[1] & 127 == 111 => {}
                Out::Transmit(packet) => {
                    if self.records.is_some() && packet.contents[..2] == [0, 1] {
                        self.records = Some(packet.contents.to_vec());
                    }
                    self.udp
                        .send_to(&packet.contents, packet.destination)
                        .unwrap();
                }
                Out::Event(Event::MediaData(data)) => self.got.push(data),
                Out::Event(Event::Closed) => self.closed = true,
                Out::Event(_) => {}
            }
        };
        let wait = due
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), Duration::from_millis(5));
        self.udp.set_read_timeout(Some(wait)).unwrap();
        let mut bytes = [0; 2_000];
        let received = self.udp.recv_from(&mut bytes);
        let input = match received {
            Ok(_) if self.loses && bytes[1] & 127 == 111 && bytes[3].is_multiple_of(5) => {
                self.lost += 1;
                str0m::Input::Timeout(Instant::now())
            }
            Ok((length, source)) => str0m::Input::Receive(
                Instant::now(),
                Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: self.udp.local_addr().unwrap(),
                    contents: bytes[..length].try_into().unwrap(),
                },
            ),
            Err(_) => str0m::Input::Timeout(Instant::now()),
        };
        self.rtc.handle_input(input).unwrap();
    }

    /// Its question whether somebody is there, as ICE asks it.
    fn question(&mut self) -> Vec<u8> {
        self.records = Some(Vec::new());
        self.until(|client| client.records.as_ref().is_some_and(|kept| !kept.is_empty()));
        self.records.take().unwrap()
    }

    fn until(&mut self, what: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !what(self) {
            assert!(Instant::now() < end, "waited too long");
            self.turn();
        }
    }
}

fn now_ns() -> u64 {
    RawTime::now().ns()
}

fn listeners(control: &dyn Control) -> usize {
    let mut count = 0;
    assert!(control.listeners(&mut |_| count += 1));
    count
}

/// Lets a client try until the endpoint has no such session any more. It must never have
/// been a listener.
fn is_sent_away(control: &dyn Control, client: &mut Client) {
    let token = format!("Authorization: Bearer {TOKEN}\r\n");
    let to = address(control);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        for _ in 0..10 {
            client.turn();
            assert_eq!(listeners(control), 0);
        }
        if ask(to, "GET", &client.session, &token, "").starts_with("HTTP/1.1 404 ") {
            break;
        }
        assert!(Instant::now() < end, "it is still there");
    }
    assert!(!matches!(control.state(), State::Ended(_)));
}

fn total(control: &dyn Control, wanted: &str) -> u64 {
    let mut found = None;
    control.report(&mut |fact| match fact {
        Fact::Total { word, value } if word.word() == wanted => found = Some(value),
        _ => {}
    });
    found.unwrap()
}

/// Gives `seconds` of sound, in time, and lets each client work meanwhile.
fn play(opened: &mut Opened<dyn Output>, seconds: u64, clients: &mut [Client]) {
    play_until(opened, clients, |index, _| index >= seconds * 50);
}

/// The same until something is so. On a busy computer packets get too old and are dropped, so a
/// fixed time of sound may not be enough.
fn play_until(
    opened: &mut Opened<dyn Output>,
    clients: &mut [Client],
    is_enough: impl Fn(u64, &[Client]) -> bool,
) {
    // As the core does it: whoever is behind begins a new line, and does not hurry after it.
    let mut start = 0;
    let end = Instant::now() + Duration::from_secs(120);
    for index in 0.. {
        if is_enough(index, clients) {
            return;
        }
        assert!(Instant::now() < end, "waited too long");
        let since = index * 20_000_000;
        let lead_ns = opened.stream.lead_ns();
        if index == 0 || now_ns() + lead_ns > start + since + 10_000_000 {
            start = now_ns() + lead_ns - since;
            let line = Line {
                format: sound::FORMAT,
                clock: Clock::Engine,
                first: index * 960,
                due: RawTime::from_ns(start + since),
                reference_ns: None,
                bus: None,
            };
            until_true(clients, || opened.stream.begin(line));
        }
        until_true(clients, || {
            now_ns() + opened.stream.lead_ns() >= start + since
        });
        let block = Block {
            first: index * 960,
            due: RawTime::from_ns(start + since),
            samples: Samples::Pcm(&[0.1; 1_920]),
        };
        until_true(clients, || opened.stream.write(block));
    }
}

/// Lets the clients work meanwhile. The limit is only there so that nothing hangs for ever.
fn until_true(clients: &mut [Client], mut what: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !what() {
        assert!(Instant::now() < end, "waited too long");
        clients.iter_mut().for_each(Client::turn);
        if clients.is_empty() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn says_what_is_lost_and_who_stalls() {
    let mut opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    let mut clients = [(); 2].map(|()| Client::new(to, Role::Whep));
    for client in &mut clients {
        client.until(|client| client.rtc.is_connected());
    }
    wait(|| listeners(&*opened.control) == 2);
    clients[0].loses = true;
    let control = opened.control.clone();
    let said = || total(&*control, "packets_lost_by_listeners");
    play_until(&mut opened, &mut clients, |_, _| said() >= 10);
    // What it lost by itself, and no more.
    assert!(said() <= clients[0].lost, "{} {}", said(), clients[0].lost);
    assert_eq!(total(&*opened.control, "listeners_stalled"), 0);

    let bad = [&[128, 111, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1], STALL].concat();
    clients[0].udp.send_to(&bad, to).unwrap();
    play(&mut opened, 1, &mut clients[1..]);
    until_true(&mut clients[1..], || listeners(&*opened.control) == 1);
    let mut stalled = 0;
    let mut why = Vec::new();
    opened.control.report(&mut |fact| match fact {
        Fact::Total { word, value } if word.word() == "listeners_stalled" => stalled = value,
        Fact::Event { reason, .. } => why.extend(reason),
        Fact::Total { .. } => {}
    });
    assert_eq!((stalled, why), (1, vec![STALLED]));
}

/// Many tabs of one computer, or many browsers behind one address.
#[test]
fn takes_many_from_one_address_at_once() {
    let opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    let mut offered = String::new();
    Client::changed(to, Role::Whep, false, None, |offer| {
        offered.clone_from(&offer);
        offer
    });
    // Slow ones, which say nothing, take places meanwhile.
    let _slow: Vec<_> = (0..20).map(|_| TcpStream::connect(to).unwrap()).collect();
    std::thread::scope(|scope| {
        for _ in 0..40 {
            scope.spawn(|| {
                let reply = ask(to, "POST", "/whep", &offer_fields(), &offered);
                assert!(reply.starts_with("HTTP/1.1 201 "), "{reply}");
            });
        }
    });
}

/// Other addresses of this computer that no loopback endpoint may send to. Empty on a computer
/// without a network.
fn addresses_of_the_network() -> Vec<IpAddr> {
    // Nothing is sent: this only asks the system which address it would use.
    [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")]
        .into_iter()
        .filter_map(|(own, far)| {
            let socket = UdpSocket::bind(own).ok()?;
            socket.connect(far).ok()?;
            Some(socket.local_addr().ok()?.ip())
        })
        .filter(|address| !address.is_loopback())
        .collect()
}

/// A peer names addresses at once and later, and connects itself. Nothing is sent to any of
/// them, as it did not show that it is there.
#[test]
fn sends_to_nobody_who_is_only_named() {
    for own in ["127.0.0.1", "::1"] {
        let own: IpAddr = own.parse().unwrap();
        // The first is on the loopback, which would be allowed. So this also shows that no
        // packet is stopped only because of where it goes.
        let baits = std::iter::once(own).chain(addresses_of_the_network());
        let baits: Vec<_> = baits
            .map(|bait| UdpSocket::bind((bait, 0)).unwrap())
            .collect();
        let mut named: Vec<String> = Vec::new();
        for bait in &baits {
            let bait = bait.local_addr().unwrap();
            named.push(format!("{} {}", bait.ip(), bait.port()));
            if let IpAddr::V4(address) = bait.ip() {
                named.push(format!("{} {}", address.to_ipv6_mapped(), bait.port()));
            }
            // As browsers hide their address.
            named.push(format!("0b6e4c1a-0000.local {}", bait.port()));
        }
        let lines: String = named
            .iter()
            .enumerate()
            .map(|(index, name)| format!("a=candidate:{index} 1 udp 9 {name} typ host\r\n"))
            .collect();
        let settings = json!({"listen": own, "token": TOKEN});
        let opened = Whep.open(&settings, sound::FORMAT).unwrap();
        let port = opened.control.settings()["port"].as_u64().unwrap() as u16;
        let to = SocketAddr::new(own, port);
        let mut client = Client::changed(to, Role::Whep, false, None, |offer| offer + &lines);
        let fields = format!(
            "Authorization: Bearer {TOKEN}\r\nIf-Match: *\r\n\
            Content-Type: application/trickle-ice-sdpfrag\r\n"
        );
        let later = ask(to, "PATCH", &client.session, &fields, &lines);
        assert!(later.starts_with("HTTP/1.1 204 "), "{later}");
        client.until(|client| client.rtc.is_connected());
        for _ in 0..200 {
            client.turn();
        }
        for bait in baits {
            // This one works, so silence is no accident.
            let probe = UdpSocket::bind((bait.local_addr().unwrap().ip(), 0)).unwrap();
            probe.send_to(b"probe", bait.local_addr().unwrap()).unwrap();
            let mut bytes = [0; 200];
            let (length, from) = bait.recv_from(&mut bytes).unwrap();
            assert_eq!(
                (&bytes[..length], from),
                (&b"probe"[..], probe.local_addr().unwrap())
            );
        }
    }
}

/// An input without its thread, so that a test can look into it, and one peer that has its
/// answer, but is not connected. The runtime must live as long.
fn by_hand() -> (tokio::runtime::Runtime, Endpoint, Client) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut settings = Settings::read(&settings(), None).unwrap();
    let sockets = bind(&mut settings).unwrap();
    let to = settings.address;
    let shared = Arc::new(Shared {
        role: Role::Whip,
        settings: Mutex::new(settings.clone()),
        state: Mutex::new(State::Starting),
        listeners: Mutex::default(),
        facts: Mutex::default(),
        changes: mpsc::unbounded_channel().0,
    });
    let sound = Sound::In(sound::input().unwrap().1);
    let provider = crypto::provider();
    let certificate = provider.dtls_provider.generate_certificate().unwrap();
    let mut endpoint = runtime
        .block_on(async {
            let own = (certificate, Arc::new(provider));
            let endpoint = Endpoint::new(shared, settings, sockets, sound, own)?;
            // From now on it can send at any time.
            endpoint.udp.writable().await?;
            io::Result::Ok(endpoint)
        })
        .unwrap();
    let made = (None, crypto::provider());
    let client = Client::answered(to, Role::Whip, false, made, |offer| {
        let reply = endpoint.handle(&Request {
            method: "POST".into(),
            path: "/whip".into(),
            token: Some(TOKEN.to_owned().into()),
            content: Some("application/sdp".into()),
            if_match: None,
            body: offer,
        });
        format!(
            "HTTP/1.1 {} \r\n{}\r\n{}",
            reply.status, reply.fields, reply.body
        )
    });
    (runtime, endpoint, client)
}

/// By the rule for what comes in alone: the rule for what goes out has no part in this.
#[test]
fn hears_nobody_outside_of_its_network() {
    let (_runtime, mut endpoint, mut client) = by_hand();
    let question = client.question();
    for far in ["10.1.2.3:5000", "192.0.2.1:5000", "[::1]:5000"] {
        endpoint.receive(&question, far.parse().unwrap());
        assert_eq!(endpoint.peers[0].sources, []);
    }
    let near = client.udp.local_addr().unwrap();
    endpoint.receive(&question, near);
    assert_eq!(endpoint.peers[0].sources, [near]);
}

/// By the rule for what goes out alone: the question gets past the other one.
#[test]
fn answers_nobody_outside_of_its_network() {
    let (_runtime, mut endpoint, mut client) = by_hand();
    let question = client.question();
    let own = endpoint.settings.address;
    let source = client.udp.local_addr().unwrap();
    let wait = Some(Duration::from_millis(200));
    client.udp.set_read_timeout(wait).unwrap();
    // As if it were in a network, so that the loopback is outside.
    for (address, answers) in [("10.1.2.3:5000".parse().unwrap(), false), (own, true)] {
        endpoint.settings.address = address;
        let input = str0m::Input::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source,
                destination: own,
                contents: question[..].try_into().unwrap(),
            },
        );
        let peer = &mut endpoint.peers[0];
        peer.rtc.handle_input(input).unwrap();
        peer.due = Instant::now();
        endpoint.turn();
        let received = client.udp.recv(&mut [0; 2_000]);
        assert_eq!(received.is_ok(), answers, "{address}");
    }
}

#[test]
fn only_the_audio_section_reaches_the_decoder() {
    let mut opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let mut listener = Client::new(address(&*opened.control), Role::Whep);
    listener.until(|client| client.rtc.is_connected());
    let one = std::slice::from_mut(&mut listener);
    play_until(&mut opened, one, |_, clients| clients[0].got.len() >= 2);

    let (_runtime, mut endpoint, client) = by_hand();
    // As after the handshake.
    endpoint.peers[0].mid = Some(client.mid);
    for (mid, is_heard) in [("other".into(), false), (client.mid, true)] {
        let mut data = listener.got.pop().unwrap();
        data.mid = mid;
        endpoint.event(0, Event::MediaData(data));
        assert_eq!(endpoint.peers[0].heard.is_some(), is_heard);
    }
}

/// Data channels, in all the ways to ask for one. Neither the answer nor the session has any.
#[test]
fn has_no_data_channels() {
    let opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    for section in [
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:x\r\na=sctp-port:5000\r\n",
        "m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:x\r\na=sctp-port:5000\r\n",
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:x\r\na=sctp-init:AQAAMAAA\r\n",
        "m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:x\r\na=sctp-init:AQAAMAAA\r\n",
    ] {
        let mut offered = String::new();
        Client::changed(to, Role::Whep, false, None, |offer| {
            offered.clone_from(&offer);
            offer
        });
        let reply = ask(to, "POST", "/whep", &offer_fields(), &(offered + section));
        assert!(reply.starts_with("HTTP/1.1 201 "), "{reply}");
        assert!(reply.contains("m=application 0 UDP/DTLS/SCTP webrtc-datachannel"));
        assert!(!reply.contains("sctp-port"), "{reply}");
    }
}

fn reasons(control: &dyn Control) -> Vec<Reason> {
    let mut reasons = Vec::new();
    control.report(&mut |fact| {
        if let Fact::Event { reason, .. } = fact {
            reasons.extend(reason);
        }
    });
    reasons
}

/// Certificates of any length that a peer may have.
#[test]
fn outlives_a_long_certificate() {
    let opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    for names in [60, 150] {
        let names: Vec<_> = (0..names)
            .map(|index| format!("a-long-name-for-the-certificate-{index}.invalid"))
            .collect();
        let long = rcgen::CertificateParams::new(names)
            .unwrap()
            .self_signed(&key)
            .unwrap();
        assert!(long.der().len() > 2_000);
        let long = DtlsCert {
            certificate: long.der().to_vec(),
            private_key: key.serialize_der(),
        };
        let mut client = Client::changed(to, Role::Whep, false, Some(long), |offer| offer);
        is_sent_away(&*opened.control, &mut client);
    }
    assert_eq!(reasons(&*opened.control), []);
    Client::new(to, Role::Whep).until(|client| client.rtc.is_connected());
}

#[test]
fn refuses_a_certificate_with_another_fingerprint() {
    let opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    let wrong = |offer: String| {
        let start = "a=fingerprint:sha-256 ";
        let lines = offer.lines().map(|line| match line.strip_prefix(start) {
            Some(_) => format!("{start}{}\r\n", ["11"; 32].join(":")),
            None => format!("{line}\r\n"),
        });
        lines.collect()
    };
    let mut client = Client::changed(to, Role::Whep, false, None, wrong);
    is_sent_away(&*opened.control, &mut client);
}

/// The other side offers no SRTP: there is everything but the keys.
#[derive(Debug)]
struct Keyless;
#[derive(Debug)]
struct KeylessSession(Box<dyn DtlsInstance>);

impl DtlsProvider for Keyless {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        crypto::provider().dtls_provider.generate_certificate()
    }

    fn new_dtls(
        &self,
        certificate: &DtlsCert,
        now: Instant,
        version: DtlsVersion,
        mtu: Option<usize>,
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        let session = crypto::provider()
            .dtls_provider
            .new_dtls(certificate, now, version, mtu)?;
        Ok(Box::new(KeylessSession(session)))
    }
}

impl DtlsInstance for KeylessSession {
    fn set_active(&mut self, active: bool) {
        self.0.set_active(active);
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.0.handle_packet(packet)
    }

    fn poll_output<'a>(&mut self, buffer: &'a mut [u8]) -> DtlsOutput<'a> {
        match self.0.poll_output(buffer) {
            DtlsOutput::KeyingMaterial(..) => DtlsOutput::Timeout(Instant::now()),
            other => other,
        }
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.0.handle_timeout(now)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.0.send_application_data(data)
    }

    fn is_active(&self) -> bool {
        self.0.is_active()
    }

    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.0.protocol_version()
    }

    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.0.close()
    }
}

#[test]
fn refuses_a_peer_without_keys() {
    let settings = Settings::read(&settings(), None).unwrap();
    let (_sink, source) = sound::output(settings.bitrate, settings.delay_ms).unwrap();
    let provider = CryptoProvider {
        dtls_provider: &Keyless,
        ..crypto::provider()
    };
    let (control, _open) = start_with(settings, Sound::Out(source), provider).unwrap();
    let mut client = Client::new(address(&*control), Role::Whep);
    is_sent_away(&*control, &mut client);
    assert_eq!(reasons(&*control), [NO_KEYS]);
}

#[test]
fn a_fault_ends_one_session_only() {
    let opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let control = &*opened.control;
    let to = address(control);
    let mut clients = [(); 2].map(|()| Client::new(to, Role::Whep));
    for client in &mut clients {
        client.until(|client| client.rtc.is_connected());
    }
    wait(|| listeners(control) == 2);
    // It looks like RTP, and comes from where the first client is.
    let bad = [&[128, 111, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1], FAULT].concat();
    clients[0].udp.send_to(&bad, to).unwrap();
    wait(|| listeners(control) == 1);
    assert_eq!(reasons(control), [FAILED]);
    for _ in 0..50 {
        clients[1].turn();
    }
    assert_eq!((listeners(control), clients[1].closed), (1, false));
    Client::new(to, Role::Whep).until(|client| client.rtc.is_connected());
    wait(|| listeners(control) == 2);
}

/// Each has 128 bits of its own.
#[test]
fn makes_its_own_names_for_ice() {
    let opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    let mut seen = std::collections::HashSet::new();
    for _ in 0..3 {
        let mut offered = String::new();
        Client::changed(to, Role::Whep, false, None, |offer| {
            offered.clone_from(&offer);
            offer
        });
        let reply = ask(to, "POST", "/whep", &offer_fields(), &offered);
        for start in ["a=ice-ufrag:", "a=ice-pwd:"] {
            let value = reply.lines().find_map(|line| line.strip_prefix(start));
            let value = value.unwrap();
            assert_eq!(value.len(), 32);
            assert!(value.bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert!(seen.insert(value.to_owned()));
        }
    }
}

#[test]
fn gives_one_address_only_some_places() {
    let doorstep = Doorstep::default();
    let [one, other] = [[127, 0, 0, 1], [127, 0, 0, 2]].map(IpAddr::from);
    let mut visits: Vec<_> = (0..CONNECTIONS_EACH)
        .map(|_| Visit::new(&doorstep, one).unwrap())
        .collect();
    assert!(Visit::new(&doorstep, one).is_none());
    assert!(Visit::new(&doorstep, other).is_some());
    visits.pop();
    assert!(Visit::new(&doorstep, one).is_some());
}

#[test]
fn takes_one_sender_after_another() {
    let mut opened = Whip.open(&settings()).unwrap();
    let to = address(&*opened.control);
    wait(|| opened.control.state() == State::Suspended(NO_SENDER));
    let mut epochs = Vec::new();
    for _ in 0..2 {
        let mut client = Client::new(to, Role::Whip);
        client.until(|client| client.rtc.is_connected());
        let mut encoder =
            ropus::Encoder::builder(48_000, ropus::Channels::Stereo, ropus::Application::Audio)
                .build()
                .unwrap();
        let mut frames = 0;
        for index in 0..20 {
            let mut bytes = [0; 1_275];
            let length = encoder.encode_float(&[0.1; 1_920], &mut bytes).unwrap();
            let writer = client.rtc.writer(client.mid).unwrap();
            let kind = writer.payload_params().next().unwrap().pt();
            let time = MediaTime::new(index * 960, Frequency::FORTY_EIGHT_KHZ);
            writer
                .write(kind, Instant::now(), time, &bytes[..length])
                .unwrap();
            for _ in 0..4 {
                client.turn();
            }
        }
        wait(|| opened.control.state() == State::Running);
        // Somebody is there already.
        let offer = "v=0\r\n";
        assert!(ask(to, "POST", "/whip", &offer_fields(), offer).starts_with("HTTP/1.1 409 "));
        let mut buffer = [0.0; 960];
        loop {
            match opened.stream.read(SamplesMut::Pcm(&mut buffer)) {
                Read::Frames {
                    epoch,
                    frames: more,
                    ..
                } => {
                    epochs.push(epoch);
                    frames += more;
                }
                other => {
                    assert_eq!(other, Read::Empty);
                    break;
                }
            }
        }
        assert_eq!(frames, 20 * 960);
        let gone = format!("Authorization: Bearer {TOKEN}\r\n");
        assert!(ask(to, "DELETE", &client.session, &gone, "").starts_with("HTTP/1.1 200 "));
        client.until(|client| client.closed);
        wait(|| opened.control.state() == State::Suspended(NO_SENDER));
    }
    epochs.dedup();
    assert_eq!(epochs.len(), 2);
    let control = opened.control;
    drop(opened.stream);
    // At once, not a little later.
    assert_eq!(control.state(), State::Ended(CLOSED));
    assert!(TcpListener::bind(to).is_ok());
    let mut facts = Vec::new();
    assert!(control.report(&mut |fact| facts.push(fact)));
    let connections = Fact::Total {
        word: Reason::new("connections"),
        value: 2,
    };
    assert!(facts.contains(&connections));
    // Four totals more, and each sender came and went.
    assert_eq!(facts.len(), 5 + 4);
}

/// GStreamer sends what it had to hold back before the connection in one go.
#[test]
fn takes_many_packets_at_once() {
    let mut opened = Whip.open(&settings()).unwrap();
    let mut client = Client::new(address(&*opened.control), Role::Whip);
    client.until(|client| client.rtc.is_connected());
    let count = 3 * DATAGRAMS as u64;
    for index in 0..count {
        let writer = client.rtc.writer(client.mid).unwrap();
        let kind = writer.payload_params().next().unwrap().pt();
        let time = MediaTime::new(index * 120, Frequency::FORTY_EIGHT_KHZ);
        // Silence of 2.5 ms.
        writer
            .write(kind, Instant::now(), time, vec![0xe4])
            .unwrap();
        while let Out::Transmit(packet) = client.rtc.poll_output().unwrap() {
            client
                .udp
                .send_to(&packet.contents, packet.destination)
                .unwrap();
        }
        client
            .rtc
            .handle_input(str0m::Input::Timeout(Instant::now()))
            .unwrap();
        while let Out::Transmit(packet) = client.rtc.poll_output().unwrap() {
            client
                .udp
                .send_to(&packet.contents, packet.destination)
                .unwrap();
        }
    }
    let (mut frames, mut buffer) = (0, [0.0; 1_920]);
    let end = Instant::now() + Duration::from_secs(5);
    while frames < count * 120 && Instant::now() < end {
        match opened.stream.read(SamplesMut::Pcm(&mut buffer)) {
            Read::Frames { frames: more, .. } => frames += more as u64,
            Read::Empty => client.turn(),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(frames, count * 120);
}

#[test]
fn sends_one_sound_to_many() {
    let mut opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    // As MediaMTX does it, one offers video too, and before the sound.
    let mut clients = [false, true, false].map(|video| Client::with(to, Role::Whep, video));
    for client in &mut clients {
        client.until(|client| client.rtc.is_connected());
    }
    let count = || {
        let mut ids = Vec::new();
        assert!(opened
            .control
            .listeners(&mut |listener| ids.push(listener.id)));
        ids.dedup();
        ids.len()
    };
    wait(|| count() == 3);
    play_until(&mut opened, &mut clients, |_, clients| {
        clients.iter().all(|client| client.got.len() >= 40)
    });
    // By its time, as a busy computer can lose one of them anywhere.
    let first: std::collections::HashMap<_, _> = clients[0]
        .got
        .iter()
        .map(|data| (data.time.numer(), data.data.clone()))
        .collect();
    for client in &clients[1..] {
        let same = client.got.iter().filter_map(|data| {
            let sound = first.get(&data.time.numer())?;
            assert_eq!(sound, &data.data);
            Some(())
        });
        assert!(same.count() >= 20);
    }

    // Another delay disturbs nobody. Another token sends everybody away.
    let change = json!({"listen": "127.0.0.1", "delay": 100});
    opened.control.apply(&change).unwrap();
    assert_eq!(opened.control.settings()["delay"], 100);
    let before = clients[0].got.len();
    play_until(&mut opened, &mut clients, |_, clients| {
        clients[0].got.len() > before
    });
    assert!(!clients[0].closed);
    let change = json!({"listen": "127.0.0.1", "token": "another-token-for-tests"});
    opened.control.apply(&change).unwrap();
    assert_eq!(address(&*opened.control), to);
    for client in &mut clients {
        client.until(|client| client.closed);
    }
    wait(|| opened.control.state() == State::Suspended(NO_LISTENER));
    // A change that fails changes nothing.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let change = json!({"listen": "127.0.0.1", "port": port});
    assert_eq!(opened.control.apply(&change), Err(PORT));
    assert_eq!(address(&*opened.control), to);
    assert!(ask(to, "GET", "/whep", "", "").starts_with("HTTP/1.1 401 "));
}

#[test]
fn keeps_to_the_rules_of_http() {
    let opened = Whip.open(&settings()).unwrap();
    let to = address(&*opened.control);
    let token = format!("Authorization: Bearer {TOKEN}\r\n");
    let status = |method: &str, path: &str, fields: &str, body: &str| {
        ask(to, method, path, fields, body)[9..12]
            .parse::<u16>()
            .unwrap()
    };
    assert_eq!(status("OPTIONS", "/whip", "", ""), 200);
    assert_eq!(status("GET", "/whip", "", ""), 401);
    assert_eq!(
        status("GET", "/whip", "Authorization: Bearer wrong\r\n", ""),
        401
    );
    assert_eq!(status("GET", "/whip", &token, ""), 204);
    assert_eq!(status("PUT", "/whip", &token, ""), 405);
    assert_eq!(status("GET", "/whep", &token, ""), 404);
    assert_eq!(status("GET", "/whipped", &token, ""), 404);
    assert_eq!(status("DELETE", "/whip/nobody", &token, ""), 404);
    assert_eq!(status("POST", "/whip", &token, "v=0"), 415);
    assert_eq!(status("POST", "/whip", &offer_fields(), "v=0"), 400);

    let client = Client::new(to, Role::Whip);
    let trickle = format!("{token}Content-Type: application/trickle-ice-sdpfrag\r\n");
    let any = format!("{trickle}If-Match: *\r\n");
    let wrong = format!("{trickle}If-Match: \"wrong\"\r\n");
    assert_eq!(status("PATCH", &client.session, &token, ""), 415);
    assert_eq!(status("PATCH", &client.session, &trickle, ""), 428);
    assert_eq!(status("PATCH", &client.session, &wrong, ""), 412);
    assert_eq!(
        status("PATCH", &client.session, &any, "a=ice-ufrag:new\r\n"),
        422
    );
    let candidate = "a=candidate:1 1 udp 1 127.0.0.1 9 typ host\r\n";
    assert_eq!(status("PATCH", &client.session, &any, candidate), 204);
}

/// Of the thread of an endpoint: how often it slept, and its time on a CPU in ns.
fn work_of_thread(port: u16) -> (u64, u64) {
    let name = format!("webrtc-{port}\n");
    // Threads of other tests end meanwhile. One that is gone is not the one looked for, and the
    // list can then miss another one, so it is read again.
    let folder = (0..10)
        .find_map(|_| {
            std::fs::read_dir("/proc/self/task")
                .unwrap()
                .filter_map(|task| Some(task.ok()?.path()))
                .find(|task| std::fs::read_to_string(task.join("comm")).is_ok_and(|text| text == name))
        })
        .expect("the thread of the endpoint");
    let status = std::fs::read_to_string(folder.join("status")).unwrap();
    let sleeps = status
        .lines()
        .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
        .unwrap();
    let time = std::fs::read_to_string(folder.join("schedstat")).unwrap();
    let time = time.split(' ').next().unwrap();
    (sleeps.trim().parse().unwrap(), time.parse().unwrap())
}

fn say_cost(what: &str, seconds: u64, port: u16, before: (u64, u64)) {
    let after = work_of_thread(port);
    println!(
        "{what}: {:.1} wake-ups and {:.3} ms of CPU per second",
        (after.0 - before.0) as f64 / seconds as f64,
        (after.1 - before.1) as f64 / 1e6 / seconds as f64
    );
}

/// It looks at nothing without a reason: 50 packets a second, and the messages of the peer.
#[test]
fn sleeps_when_there_is_nothing_to_do() {
    let mut opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    let sleeps = || work_of_thread(to.port()).0;
    // Once it has begun, nothing wakes it at all.
    wait(|| opened.control.state() == State::Suspended(NO_LISTENER));
    std::thread::sleep(Duration::from_millis(200));
    let before = sleeps();
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(sleeps(), before);

    let mut client = Client::new(to, Role::Whep);
    client.until(|client| client.rtc.is_connected());
    wait(|| listeners(&*opened.control) == 1);
    // A busy computer makes this last longer, so count for each second.
    let mut in_a_second = |work: &mut dyn FnMut(&mut Client)| {
        let (before, begin) = (sleeps(), Instant::now());
        work(&mut client);
        (sleeps() - before) as f64 / begin.elapsed().as_secs_f64()
    };
    let silent = in_a_second(&mut |client| {
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            client.turn();
        }
    });
    let playing = in_a_second(&mut |client| play(&mut opened, 2, std::slice::from_mut(client)));
    // To look every 5 ms was 200.
    assert!(silent < 40.0 && playing < 130.0, "{silent} {playing}");
}

/// Run it alone, in a release build: `cargo test --release costs -- --ignored --nocapture`.
#[test]
#[ignore = "measures"]
fn costs() {
    const SECONDS: u64 = 5;
    for count in [0, 1, 3] {
        let mut opened = Whep.open(&settings(), sound::FORMAT).unwrap();
        let to = address(&*opened.control);
        let mut clients: Vec<_> = (0..count).map(|_| Client::new(to, Role::Whep)).collect();
        for client in &mut clients {
            client.until(|client| client.rtc.is_connected());
        }
        wait(|| listeners(&*opened.control) == count);
        let running = std::sync::atomic::AtomicBool::new(true);
        std::thread::scope(|scope| {
            for client in &mut clients {
                scope.spawn(|| {
                    while running.load(std::sync::atomic::Ordering::Relaxed) {
                        client.turn();
                    }
                });
            }
            let before = work_of_thread(to.port());
            if count == 0 {
                std::thread::sleep(Duration::from_secs(SECONDS));
            } else {
                play_blocks(&mut opened, SECONDS);
            }
            say_cost(&format!("{count} listeners"), SECONDS, to.port(), before);
            running.store(false, std::sync::atomic::Ordering::Relaxed);
        });
        for client in &clients {
            assert!(
                client.got.len() as u64 + 25 >= SECONDS * 50,
                "{}",
                client.got.len()
            );
        }
    }
}

/// In blocks of 5 ms, as the renderer gives them.
fn play_blocks(opened: &mut Opened<dyn Output>, seconds: u64) {
    let start = now_ns() + opened.stream.lead_ns();
    assert!(opened.stream.begin(Line {
        format: sound::FORMAT,
        clock: Clock::Engine,
        first: 0,
        due: RawTime::from_ns(start),
        reference_ns: None,
        bus: None,
    }));
    let sound: Vec<_> = (0..480)
        .map(|index| (index as f32 * 0.05).sin() * 0.2)
        .collect();
    for index in 0..seconds * 200 {
        let due_ns = start + index * 5_000_000;
        let wait = due_ns.saturating_sub(opened.stream.lead_ns() + now_ns());
        std::thread::sleep(Duration::from_nanos(wait));
        assert!(opened.stream.write(Block {
            first: index * 240,
            due: RawTime::from_ns(due_ns),
            samples: Samples::Pcm(&sound),
        }));
    }
}

/// What is lost on the way, as in the test of the other IP audio: so many of a hundred, each
/// by itself, or in bursts, in which another one follows with a probability of 4/5.
#[derive(Clone, Copy, Debug)]
struct Loss {
    percent: u64,
    bursts: bool,
}

impl Loss {
    /// For each packet whether it is lost. The same in every run.
    fn dice(self, count: u64) -> Vec<bool> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut throw = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        let share = self.percent as f64 / 100.0;
        // So that bursts lose the same share in all.
        let begins = share / 5.0 / (1.0 - share);
        let mut lost = false;
        (0..count)
            .map(|_| {
                lost = match (self.bursts, lost) {
                    (false, _) => throw() < share,
                    (true, true) => throw() < 0.8,
                    (true, false) => throw() < begins,
                };
                lost
            })
            .collect()
    }
}

struct Arrived {
    lost: u64,
    sent: u64,
    heard: u64,
    said_lost: u64,
    epochs: u64,
    /// From the sender's writing to the renderer's reading, in ms, in order.
    delays: Vec<f64>,
    /// Of the last packet.
    at_end: f64,
}

/// `count` packets of 20 ms, in time, to a real endpoint.
fn send_with_loss(loss: Loss, count: u64) -> Arrived {
    let mut opened = Whip.open(&settings()).unwrap();
    let mut client = Client::new(address(&*opened.control), Role::Whip);
    client.until(|client| client.rtc.is_connected());
    let mut encoder =
        ropus::Encoder::builder(48_000, ropus::Channels::Stereo, ropus::Application::Audio)
            .build()
            .unwrap();
    let mut written = Vec::new();
    let mut arrived = Arrived {
        lost: 0,
        sent: count,
        heard: 0,
        said_lost: 0,
        epochs: 0,
        delays: Vec::new(),
        at_end: 0.0,
    };
    let (mut last_epoch, mut origin) = (None, None);
    let dice = loss.dice(count);
    let begin = Instant::now();
    let end = begin + Duration::from_millis(count * 20 + 300);
    let mut buffer = [0.0; 1_920];
    while Instant::now() < end || (written.len() as u64) < count {
        let index = written.len() as u64;
        if index < count && begin.elapsed() >= Duration::from_millis(index * 20) {
            let mut bytes = [0; 1_275];
            let length = encoder.encode_float(&[0.1; 1_920], &mut bytes).unwrap();
            let writer = client.rtc.writer(client.mid).unwrap();
            let kind = writer.payload_params().next().unwrap().pt();
            let time = MediaTime::new(index * 960, Frequency::FORTY_EIGHT_KHZ);
            writer
                .write(kind, Instant::now(), time, &bytes[..length])
                .unwrap();
            written.push(now_ns());
            // The first and the last arrive, so that the count has both ends.
            let is_lost = dice[index as usize] && index != 0 && index + 1 != count;
            arrived.lost += u64::from(is_lost);
            client.drops = is_lost;
            client.turn();
            client.turn();
            client.drops = false;
        } else {
            client.turn();
        }
        loop {
            match opened.stream.read(SamplesMut::Pcm(&mut buffer)) {
                Read::Frames {
                    epoch,
                    first,
                    frames,
                    ..
                } => {
                    arrived.epochs += u64::from(last_epoch.replace(epoch) != Some(epoch));
                    let since = first - *origin.get_or_insert(first);
                    arrived.heard += frames as u64;
                    if since.is_multiple_of(960) {
                        let delay = now_ns() - written[(since / 960) as usize];
                        arrived.delays.push(delay as f64 / 1e6);
                    }
                }
                Read::Lost { frames, .. } => arrived.said_lost += frames,
                _ => break,
            }
        }
    }
    arrived.at_end = *arrived.delays.last().unwrap();
    arrived.delays.sort_by(f64::total_cmp);
    arrived
}

fn check_loss(arrived: &Arrived, loss: Loss) {
    let frames = arrived.sent * 960;
    // Everything that came is heard, and the rest is said to be lost.
    assert_eq!(arrived.heard, frames - arrived.lost * 960, "{loss:?}");
    assert_eq!(arrived.said_lost, arrived.lost * 960, "{loss:?}");
    assert_eq!(arrived.epochs, 1, "{loss:?}");
}

/// The same in made-up time, so that a busy computer changes nothing: a sender, the loss, a peer
/// as the endpoint makes it, the decoder and the queue. Not in it: sockets and the thread.
fn send_in_made_up_time(loss: Loss, count: u64) -> Arrived {
    const STEP: Duration = Duration::from_millis(1);
    let begin = Instant::now();
    let raw = |at: Instant| RawTime::from_ns(1_000_000_000 + (at - begin).as_nanos() as u64);
    let addresses = ["10.0.0.1:5000", "10.0.0.2:5000"].map(|text| text.parse().unwrap());
    let provider = Arc::new(crypto::provider());
    let certificate = provider.dtls_provider.generate_certificate().unwrap();
    let mut peers = [
        RtcConfig::new().set_crypto_provider(provider.clone()),
        configuration(provider, certificate),
    ]
    .map(|configuration| configuration.build(begin));
    for (peer, address) in peers.iter_mut().zip(addresses) {
        peer.add_local_candidate(Candidate::host(address, "udp").unwrap());
    }
    let mut change = peers[0].sdp_api();
    let mid = change.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
    let (offer, pending) = change.apply().unwrap();
    let answer = peers[1].sdp_api().accept_offer(offer).unwrap();
    peers[0].sdp_api().accept_answer(pending, answer).unwrap();

    let (mut reader, mut feed) = sound::input().unwrap();
    let dice = loss.dice(count);
    let mut arrived = Arrived {
        lost: 0,
        sent: count,
        heard: 0,
        said_lost: 0,
        epochs: 0,
        delays: Vec::new(),
        at_end: 0.0,
    };
    let mut wires = [VecDeque::new(), VecDeque::new()];
    let (mut last_epoch, mut origin) = (None, None);
    let mut written: Vec<Instant> = Vec::new();
    let mut now = begin;
    while written.len() < count as usize || now < written[written.len() - 1] + 300 * STEP {
        now += STEP;
        assert!(
            now < begin + Duration::from_secs(10 + count / 50),
            "it hangs"
        );
        let index = written.len() as u64;
        let is_due = written.last().is_none_or(|&last| now >= last + 20 * STEP);
        let mut is_lost = false;
        if index < count && is_due && peers.iter().all(Rtc::is_connected) {
            let writer = peers[0].writer(mid).unwrap();
            let kind = writer.payload_params().next().unwrap().pt();
            let time = MediaTime::new(index * 960, Frequency::FORTY_EIGHT_KHZ);
            // Silence of 20 ms.
            writer.write(kind, now, time, vec![0xfc]).unwrap();
            written.push(now);
            is_lost = dice[index as usize] && index != 0 && index + 1 != count;
            arrived.lost += u64::from(is_lost);
        }
        for me in 0..2 {
            peers[me].handle_input(str0m::Input::Timeout(now)).unwrap();
            loop {
                match peers[me].poll_output().unwrap() {
                    Out::Timeout(_) => {
                        let Some(bytes) = wires[me].pop_front() else {
                            break;
                        };
                        let bytes: Vec<u8> = bytes;
                        let receive = Receive {
                            proto: Protocol::Udp,
                            source: addresses[1 - me],
                            destination: addresses[me],
                            contents: bytes.as_slice().try_into().unwrap(),
                        };
                        peers[me]
                            .handle_input(str0m::Input::Receive(now, receive))
                            .unwrap();
                    }
                    Out::Transmit(packet) => {
                        let is_sound = packet.contents[0] >> 6 == 2
                            && !(64..=95).contains(&(packet.contents[1] & 127));
                        if !(me == 0 && is_lost && is_sound) {
                            wires[1 - me].push_back(packet.contents.to_vec());
                        }
                    }
                    Out::Event(Event::MediaData(data)) => {
                        let seen = Moment {
                            at: raw(data.network_time),
                            error_ns: 0,
                        };
                        let time = data.time.rebase(Frequency::FORTY_EIGHT_KHZ).numer();
                        feed.take(time, &data.data, seen, None);
                    }
                    Out::Event(_) => {}
                }
            }
        }
        let mut buffer = [0.0; 1_920];
        loop {
            match reader.read(SamplesMut::Pcm(&mut buffer)) {
                Read::Frames {
                    epoch,
                    first,
                    frames,
                    ..
                } => {
                    arrived.epochs += u64::from(last_epoch.replace(epoch) != Some(epoch));
                    let since = first - *origin.get_or_insert(first);
                    arrived.heard += frames as u64;
                    if since.is_multiple_of(960) {
                        let delay = now - written[(since / 960) as usize];
                        arrived.delays.push(delay.as_secs_f64() * 1e3);
                    }
                }
                Read::Lost { frames, .. } => arrived.said_lost += frames,
                _ => break,
            }
        }
    }
    arrived.at_end = *arrived.delays.last().unwrap();
    arrived.delays.sort_by(f64::total_cmp);
    arrived
}

/// Lost packets take nothing with them, and the waiting for them does not add up.
#[test]
fn hears_all_that_was_not_lost() {
    for bursts in [false, true] {
        for percent in [0, 1, 3, 5, 10, 25] {
            let loss = Loss { percent, bursts };
            let arrived = send_in_made_up_time(loss, 1_000);
            assert_eq!(arrived.lost > 0, percent > 0);
            check_loss(&arrived, loss);
            // One wait for a hole, and the packet after it, which shows the hole.
            let longest = arrived.delays.last().unwrap();
            let most = if percent == 0 { 2.0 } else { 62.0 };
            assert!(*longest <= most, "{loss:?}: {longest}");
        }
    }
}

/// `cargo test loss_table -- --ignored --nocapture`
#[test]
#[ignore = "measures"]
fn loss_table() {
    println!(
        "| Lost | | Really lost | Heard of what arrived | Delay p50, p99, worst, at the end |"
    );
    for bursts in [false, true] {
        for percent in [0, 1, 3, 5, 10, 25] {
            let loss = Loss { percent, bursts };
            // 20 seconds.
            let arrived = send_with_loss(loss, 1_000);
            check_loss(&arrived, loss);
            let at =
                |part: f64| arrived.delays[((arrived.delays.len() - 1) as f64 * part) as usize];
            println!(
                "| {percent} % | {} | {:.1} % | {:.1} % | {:.1}, {:.1}, {:.1}, {:.1} ms |",
                if bursts { "bursts" } else { "random" },
                arrived.lost as f64 / arrived.sent as f64 * 100.0,
                arrived.heard as f64 / ((arrived.sent - arrived.lost) * 960) as f64 * 100.0,
                at(0.5),
                at(0.99),
                at(1.0),
                arrived.at_end
            );
        }
    }
}

/// `cargo test keeps_so_much -- --ignored --nocapture`, alone.
#[test]
#[ignore = "measures"]
fn keeps_so_much_of_peers_that_never_connect() {
    let used = || -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
        let number = line.unwrap().trim().split(' ').next().unwrap();
        number.parse().unwrap()
    };
    let opened = Whep.open(&settings(), sound::FORMAT).unwrap();
    let to = address(&*opened.control);
    let mut offered = String::new();
    Client::changed(to, Role::Whep, false, None, |offer| {
        offered.clone_from(&offer);
        offer
    });
    // As much as is taken, in several kinds of lines.
    let mut longest = 0;
    for name in [
        "a=ssrc:7 cname:x\r\n",
        "a=extmap:9 urn:x\r\n",
        "a=rtpmap:9 x/1\r\n",
        "a=x\r\n",
    ] {
        let fits =
            |count: &usize| sdp::offer(&(offered.clone() + &name.repeat(*count)), Role::Whep);
        let most = (0..4_000)
            .rev()
            .find(|count| fits(count).is_some())
            .unwrap();
        let large = offered.clone() + &name.repeat(most);
        let (before, begin) = (used(), Instant::now());
        let mut taken = 0;
        for _ in 0..CONNECTING + 2 {
            let one = Instant::now();
            let reply = ask(to, "POST", "/whep", &offer_fields(), &large);
            taken += usize::from(reply.starts_with("HTTP/1.1 201 "));
            longest = longest.max(one.elapsed().as_micros());
        }
        println!(
            "{name:?} x {most}: {taken} taken, {} KiB more, {:?} in all, longest {longest} us",
            used() - before.min(used()),
            begin.elapsed()
        );
        // They go by themselves.
        std::thread::sleep(CONNECT_TIME + Duration::from_secs(1));
    }
}
