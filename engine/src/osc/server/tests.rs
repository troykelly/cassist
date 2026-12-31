// SPDX-License-Identifier: Apache-2.0
//! Over the network of this computer.
use super::*;
use crate::osc::{
    control::{Command, Output, State},
    parse, Arg, Message,
};
use std::{future::Future, sync::Mutex};

const VOLUME: &str = "/cassist/output/kitchen/volume";

/// Does what it is told, and says so.
struct House {
    volume: Mutex<f32>,
    /// All that it was told.
    told: Mutex<Vec<f32>>,
    news: watch::Sender<u64>,
}

impl Router for House {
    fn state(&self) -> Arc<State> {
        Arc::new(State {
            outputs: vec![Output {
                id: "kitchen".into(),
                name: "Kitchen".into(),
                is_available: true,
                volume: Some(*self.volume.lock().unwrap()),
            }],
            ..State::default()
        })
    }
    fn apply(&self, command: Command) -> Result<(), &'static str> {
        let Command::Volume { volume, .. } = command else {
            return Err("unexpected");
        };
        *self.volume.lock().unwrap() = volume;
        self.told.lock().unwrap().push(volume);
        self.news.send_modify(|number| *number += 1);
        Ok(())
    }
}

/// A server that allows this computer, and its port.
async fn serve_house(access: Access, address: &str, feedback_port: u16) -> (Arc<House>, u16) {
    let sender = Sender {
        address: address.parse().unwrap(),
        access,
        feedback_port,
        with_titles: false,
    };
    let server = Server::bind(0, vec![sender]).unwrap();
    let port = server.port().unwrap();
    let (news, heard) = watch::channel(0);
    let house = Arc::new(House {
        volume: Mutex::new(0.0),
        told: Mutex::default(),
        news,
    });
    tokio::spawn(server.run(Arc::clone(&house) as Arc<dyn Router>, heard));
    (house, port)
}

fn message(address: &str, args: Vec<Arg<'_>>) -> Vec<u8> {
    Message { address, args }.write()
}

fn wrap(framing: Framing, packet: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    framing.wrap(packet, &mut bytes);
    bytes
}

/// Whether it is this address with this number.
fn says(packet: &[u8], address: &str, number: f64) -> bool {
    let bundles = parse(packet).unwrap();
    let message = &bundles[0].messages[0];
    message.address == address && message.args[0].number() == Some(number)
}

async fn soon<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), future)
        .await
        .expect("in time")
}

/// Everything that comes, up to this value.
async fn until(socket: &UdpSocket, address: &str, number: f64) {
    let mut packet = [0; 500];
    loop {
        let (length, _) = soon(socket.recv_from(&mut packet)).await.unwrap();
        if says(&packet[..length], address, number) {
            return;
        }
    }
}

#[tokio::test]
async fn answers_and_news_go_to_the_feedback_port() {
    let feedback = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = feedback.local_addr().unwrap().port();
    let (house, port) = serve_house(Access::Control, "127.0.0.1", port).await;
    let controller = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    controller.connect(("127.0.0.1", port)).await.unwrap();
    let subscribe = message("/cassist/subscribe", vec![Arg::Int(1)]);
    controller.send(&subscribe).await.unwrap();
    until(&feedback, VOLUME, 0.0).await;
    let louder = message(VOLUME, vec![Arg::Float(0.5)]);
    controller.send(&louder).await.unwrap();
    until(&feedback, VOLUME, 0.5).await;
    // Many changes at once are few messages, but the last value always comes.
    for step in 1..=100 {
        house
            .apply(Command::Volume {
                to: "kitchen".into(),
                volume: step as f32 / 128.0,
            })
            .unwrap();
    }
    until(&feedback, VOLUME, 100.0 / 128.0).await;
    // Not a single byte to where the packets came from.
    let nothing = controller.try_recv(&mut [0; 9]);
    assert_eq!(nothing.unwrap_err().kind(), io::ErrorKind::WouldBlock);
}

/// Fixed OSC 1.0 bytes, generated with rosc 0.11.4, interoperate with the real UDP endpoint.
#[tokio::test]
async fn independent_osc_bytes_control_volume_and_receive_complete_feedback() {
    let feedback = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let feedback_port = feedback.local_addr().unwrap().port();
    let (house, port) = serve_house(Access::Control, "127.0.0.1", feedback_port).await;
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    peer.connect(("127.0.0.1", port)).await.unwrap();

    // rosc 0.11.4 encoder output for /cassist/subscribe [Int(1)].
    const SUBSCRIBE: &[u8] = &[
        0x2f, 0x63, 0x61, 0x73, 0x73, 0x69, 0x73, 0x74, 0x2f, 0x73, 0x75, 0x62, 0x73, 0x63, 0x72,
        0x69, 0x62, 0x65, 0x00, 0x00, 0x2c, 0x69, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
    ];
    // rosc 0.11.4 encoder output for /cassist/output/kitchen/volume [Float(0.5)].
    const SET_HALF: &[u8] = &[
        0x2f, 0x63, 0x61, 0x73, 0x73, 0x69, 0x73, 0x74, 0x2f, 0x6f, 0x75, 0x74, 0x70, 0x75, 0x74,
        0x2f, 0x6b, 0x69, 0x74, 0x63, 0x68, 0x65, 0x6e, 0x2f, 0x76, 0x6f, 0x6c, 0x75, 0x6d, 0x65,
        0x00, 0x00, 0x2c, 0x66, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00,
    ];
    // Complete initial feedback for this one output. The exact packet bytes also pin type tags.
    const INITIAL: [(&str, &[u8]); 4] = [
        (
            "/cassist/output/kitchen/available",
            &[
                0x2f, 0x63, 0x61, 0x73, 0x73, 0x69, 0x73, 0x74, 0x2f, 0x6f, 0x75, 0x74, 0x70, 0x75,
                0x74, 0x2f, 0x6b, 0x69, 0x74, 0x63, 0x68, 0x65, 0x6e, 0x2f, 0x61, 0x76, 0x61, 0x69,
                0x6c, 0x61, 0x62, 0x6c, 0x65, 0x00, 0x00, 0x00, 0x2c, 0x69, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x01,
            ],
        ),
        (
            "/cassist/output/kitchen/name",
            &[
                0x2f, 0x63, 0x61, 0x73, 0x73, 0x69, 0x73, 0x74, 0x2f, 0x6f, 0x75, 0x74, 0x70, 0x75,
                0x74, 0x2f, 0x6b, 0x69, 0x74, 0x63, 0x68, 0x65, 0x6e, 0x2f, 0x6e, 0x61, 0x6d, 0x65,
                0x00, 0x00, 0x00, 0x00, 0x2c, 0x73, 0x00, 0x00, 0x4b, 0x69, 0x74, 0x63, 0x68, 0x65,
                0x6e, 0x00,
            ],
        ),
        (
            "/cassist/output/kitchen/source",
            &[
                0x2f, 0x63, 0x61, 0x73, 0x73, 0x69, 0x73, 0x74, 0x2f, 0x6f, 0x75, 0x74, 0x70, 0x75,
                0x74, 0x2f, 0x6b, 0x69, 0x74, 0x63, 0x68, 0x65, 0x6e, 0x2f, 0x73, 0x6f, 0x75, 0x72,
                0x63, 0x65, 0x00, 0x00, 0x2c, 0x73, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
        (
            VOLUME,
            &[
                0x2f, 0x63, 0x61, 0x73, 0x73, 0x69, 0x73, 0x74, 0x2f, 0x6f, 0x75, 0x74, 0x70, 0x75,
                0x74, 0x2f, 0x6b, 0x69, 0x74, 0x63, 0x68, 0x65, 0x6e, 0x2f, 0x76, 0x6f, 0x6c, 0x75,
                0x6d, 0x65, 0x00, 0x00, 0x2c, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
        ),
    ];

    peer.send(SUBSCRIBE).await.unwrap();
    let mut bytes = [0; 512];
    let mut received = [false; INITIAL.len()];
    let initial_feedback = async {
        for _ in 0..INITIAL.len() {
            let (length, _) = feedback.recv_from(&mut bytes).await.unwrap();
            let packet = &bytes[..length];
            let parsed = parse(packet).expect("feedback must be a decodable OSC message");
            assert_eq!(parsed.len(), 1, "one OSC bundle per datagram");
            assert_eq!(parsed[0].messages.len(), 1, "one OSC message per datagram");
            let message = &parsed[0].messages[0];
            let index = INITIAL
                .iter()
                .position(|(address, _)| *address == message.address)
                .expect("only declared initial state messages are supported");
            assert!(!received[index], "initial state message is unique");
            assert_eq!(packet, INITIAL[index].1, "exact OSC wire bytes and type");
            match index {
                0 => assert!(matches!(message.args.as_slice(), [Arg::Int(1)])),
                1 => {
                    assert!(
                        matches!(message.args.as_slice(), [Arg::Text(value)] if value == "Kitchen")
                    )
                }
                2 => assert!(
                    matches!(message.args.as_slice(), [Arg::Text(value)] if value.is_empty())
                ),
                3 => {
                    assert!(matches!(message.args.as_slice(), [Arg::Float(value)] if *value == 0.0))
                }
                _ => unreachable!(),
            }
            received[index] = true;
        }
    };
    soon(initial_feedback).await;
    assert!(
        received.into_iter().all(|seen| seen),
        "complete initial state"
    );
    assert!(
        timeout(Duration::from_millis(100), feedback.recv_from(&mut bytes))
            .await
            .is_err(),
        "no extra initial-state feedback packet during quiet window"
    );

    peer.send(SET_HALF).await.unwrap();
    let (length, _) = soon(feedback.recv_from(&mut bytes)).await.unwrap();
    let changed = &bytes[..length];
    assert_eq!(
        changed, SET_HALF,
        "one exact changed-volume feedback packet"
    );
    let parsed = parse(changed).expect("changed feedback must be a decodable OSC message");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].messages.len(), 1);
    assert_eq!(parsed[0].messages[0].address, VOLUME);
    assert!(matches!(parsed[0].messages[0].args.as_slice(), [Arg::Float(value)] if *value == 0.5));
    assert_eq!(*house.volume.lock().unwrap(), 0.5);
    assert_eq!(*house.told.lock().unwrap(), [0.5]);
    // Hold a bounded quiet window after the change: one matching packet must not
    // conceal a duplicate or unrelated feedback datagram queued just afterward.
    assert!(
        timeout(Duration::from_millis(100), feedback.recv_from(&mut bytes))
            .await
            .is_err(),
        "no second changed-phase packet during quiet window"
    );
}

/// In the name of a controller, somebody asks for the whole state a thousand times a second.
#[test]
fn a_forged_address_makes_no_flood() {
    let outputs = |volume| {
        let output = |index| Output {
            id: format!("o{index}"),
            name: "x".repeat(40),
            is_available: true,
            volume: Some(volume),
        };
        Arc::new(State {
            outputs: (0..300).map(output).collect(),
            ..State::default()
        })
    };
    struct Big(Mutex<Arc<State>>);
    impl Router for Big {
        fn state(&self) -> Arc<State> {
            Arc::clone(&self.0.lock().unwrap())
        }
        fn apply(&self, _: Command) -> Result<(), &'static str> {
            Ok(())
        }
    }
    let router = Arc::new(Big(Mutex::new(outputs(0.0))));
    let teller = Teller::new(Arc::clone(&router) as Arc<dyn Router>);
    let sender = Sender {
        address: "192.168.1.20".parse().unwrap(),
        access: Access::default(),
        feedback_port: 9_000,
        with_titles: false,
    };
    assert_eq!(sender.access, Access::View);
    let begin = Instant::now();
    let mut remote = Remote::new(&sender, true, begin);
    assert_eq!(remote.to, "[::ffff:192.168.1.20]:9000".parse().unwrap());
    let ask = message("/cassist/subscribe", vec![]);
    // It must not come back in full.
    let long = message(&format!("/{}", "x".repeat(60_000)), vec![]);
    let (mut sent, mut names) = (Vec::new(), 0);
    for ms in 0..12_000_u32 {
        let now = begin + Duration::from_millis(ms.into());
        remote.session.take(&ask, 0, &teller);
        remote.session.take(&long, 0, &teller);
        while let Some(packet) = remote.next(&teller, now) {
            names += u32::from(
                parse(&packet).unwrap()[0].messages[0]
                    .address
                    .ends_with("o7/name"),
            );
            // As it is on the wire with IPv4, without what is counted for safety.
            sent.push((ms, packet.len() + 28));
        }
    }
    // At the beginning, after five seconds, and after ten.
    assert_eq!(names, 3);
    for (index, (from, _)) in sent.iter().enumerate() {
        let second = sent[index..].iter().take_while(|(at, _)| at - from < 1_000);
        let bytes: usize = second.map(|(_, bytes)| bytes).sum();
        assert!(bytes as i64 <= BURST + BYTES_PER_SECOND + 100, "{bytes}");
    }
    // When everything changes faster than it may be told, the last values still arrive, and
    // nothing wakes this without need.
    let mut now = begin + Duration::from_secs(20);
    let mut last = Vec::new();
    for step in 1..=50_u8 {
        *router.0.lock().unwrap() = outputs(f32::from(step) / 64.0);
        remote.session.notice();
        now += Duration::from_millis(10);
        while remote.next(&teller, now).is_some() {}
    }
    let mut wakes = 0;
    while let Some(at) = remote.wakes_at() {
        wakes += 1;
        now = now.max(at);
        while let Some(packet) = remote.next(&teller, now) {
            last.push(packet);
        }
    }
    let packets = last.len();
    let volume = message("/cassist/output/o7/volume", vec![Arg::Float(50.0 / 64.0)]);
    assert!(last.iter().any(|packet| **packet == *volume));
    // Each time there was something to send.
    assert!(wakes <= packets + 3, "{wakes} {packets}");
    // One that is longer than all that may go at once goes once, and is paid for.
    let mut remote = Remote::new(&sender, true, begin);
    let huge: Packet = vec![0; 60_000].into();
    remote.outbox.extend([Arc::clone(&huge), huge]);
    assert!(remote.next(&teller, begin).is_some() && remote.next(&teller, begin).is_none());
    let next = remote.wakes_at().unwrap() - begin;
    assert!(next > Duration::from_millis(900) && next < Duration::from_millis(1_000));
    assert!(remote.next(&teller, begin + next).is_some());
}

#[test]
fn a_volume_burst_sends_only_the_last_change_at_the_feedback_deadline() {
    let house = Arc::new(House {
        volume: Mutex::new(0.0),
        told: Mutex::default(),
        news: watch::channel(0).0,
    });
    let teller = Teller::new(Arc::clone(&house) as Arc<dyn Router>);
    let sender = Sender {
        address: "127.0.0.1".parse().unwrap(),
        access: Access::Control,
        feedback_port: 9_000,
        with_titles: false,
    };
    let begin = Instant::now();
    let mut remote = Remote::new(&sender, false, begin);
    let subscribe = message("/cassist/subscribe", vec![]);
    remote.session.take(&subscribe, 0, &teller);
    // Drain the initial snapshot before counting changes.
    assert!(remote.next(&teller, begin).is_some());
    while remote.next(&teller, begin).is_some() {}
    assert_eq!(remote.wakes_at(), None);

    let deadline = begin + NEWS_EVERY;
    for step in 1..=64_u8 {
        let update = message(VOLUME, vec![Arg::Float(f32::from(step) / 64.0)]);
        remote.session.take(&update, 0, &teller);
        remote.session.notice();
        assert!(remote
            .next(&teller, begin + NEWS_EVERY / 65 * step.into())
            .is_none());
    }
    assert_eq!(house.told.lock().unwrap().len(), 64);
    assert_eq!(remote.wakes_at(), Some(deadline));
    let packet = remote.next(&teller, deadline).unwrap();
    assert_eq!(&*packet, message(VOLUME, vec![Arg::Float(1.0)]));
    assert!(remote.next(&teller, deadline).is_none());
    assert_eq!(remote.wakes_at(), None);
    assert!(remote.next(&teller, deadline + NEWS_EVERY).is_none());
}

/// Other systems have only one address of their own.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn whoever_is_not_allowed_gets_nothing() {
    let feedback = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let its_port = feedback.local_addr().unwrap().port();
    let (house, port) = serve_house(Access::Control, "127.0.0.2", its_port).await;
    let louder = message(VOLUME, vec![Arg::Float(1.0)]);
    let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    stranger
        .send_to(&louder, ("127.0.0.1", port))
        .await
        .unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    // It is closed without a word.
    let _ = stream.write_all(&wrap(Framing::Size, &louder)).await;
    let mut bytes = Vec::new();
    let _ = soon(stream.read_to_end(&mut bytes)).await;
    assert!(bytes.is_empty());
    // The one that is allowed is heard after both.
    let allowed = UdpSocket::bind("127.0.0.2:0").await.unwrap();
    let ask = message("/cassist/state", vec![]);
    allowed.send_to(&ask, ("127.0.0.1", port)).await.unwrap();
    // To the feedback port of its own address, where nobody is. So only the volume counts.
    let quiet = message(VOLUME, vec![Arg::Float(0.5)]);
    allowed.send_to(&quiet, ("127.0.0.1", port)).await.unwrap();
    soon(async {
        while house.told.lock().unwrap().is_empty() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert_eq!(*house.told.lock().unwrap(), [0.5]);
    let nothing = stranger.try_recv(&mut [0; 9]);
    assert_eq!(nothing.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    let nothing = feedback.try_recv(&mut [0; 9]);
    assert_eq!(nothing.unwrap_err().kind(), io::ErrorKind::WouldBlock);
}

#[tokio::test]
async fn tcp_answers_on_the_same_connection_in_the_same_way() {
    let (_, port) = serve_house(Access::Control, "127.0.0.1", 9).await;
    let mut held = Vec::new();
    for framing in [Framing::Size, Framing::Slip] {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let subscribe = wrap(framing, &message("/cassist/subscribe", vec![]));
        let volume = if framing == Framing::Size { 0.25 } else { 0.75 };
        let louder = wrap(framing, &message(VOLUME, vec![Arg::Float(volume)]));
        stream.write_all(&subscribe).await.unwrap();
        stream.write_all(&louder).await.unwrap();
        let mut unwrapper = Unwrapper::default();
        let mut bytes = [0; 100];
        let mut is_there = false;
        while !is_there {
            let length = soon(stream.read(&mut bytes)).await.unwrap();
            assert!(length > 0);
            let look = |packet: &[u8]| is_there |= says(packet, VOLUME, volume.into());
            unwrapper.take(&bytes[..length], look).unwrap();
        }
        assert_eq!(unwrapper.framing(), Some(framing));
        held.push(stream);
    }
    // Rubbish ends only the connection that sent it.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(&[0xff; 4]).await.unwrap();
    stream.write_all(&[0xdb, 0]).await.unwrap();
    let mut bytes = Vec::new();
    let _ = soon(stream.read_to_end(&mut bytes)).await;
    // There is a limit, and a place is free again after that.
    while held.len() < MAX_CONNECTIONS {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let ask = wrap(Framing::Size, &message("/cassist/state", vec![]));
        let _ = stream.write_all(&ask).await;
        if matches!(soon(stream.read(&mut [0; 4])).await, Ok(1..)) {
            held.push(stream);
        }
    }
    let mut one_more = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(!matches!(soon(one_more.read(&mut [0; 4])).await, Ok(1..)));
}
