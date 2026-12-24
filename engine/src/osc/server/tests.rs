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

/// In the name of a controller, somebody asks for the whole state a thousand times a second.
#[test]
fn a_forged_address_makes_no_flood() {
    let (news, _) = watch::channel(0);
    let state = Mutex::new(Arc::new(State::default()));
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
    struct Big(Mutex<Arc<State>>, watch::Sender<u64>);
    impl Router for Big {
        fn state(&self) -> Arc<State> {
            Arc::clone(&self.0.lock().unwrap())
        }
        fn apply(&self, _: Command) -> Result<(), &'static str> {
            Ok(())
        }
    }
    let router = Big(state, news);
    *router.0.lock().unwrap() = outputs(0.0);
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
    let (mut sent, mut names) = (Vec::new(), 0);
    for ms in 0..12_000_u32 {
        let now = begin + Duration::from_millis(ms.into());
        remote.session.take(&ask, 0, &router);
        while let Some(packet) = remote.next(&router, now) {
            names += u32::from(
                parse(&packet).unwrap()[0].messages[0]
                    .address
                    .ends_with("o7/name"),
            );
            sent.push((ms, cost_of(&packet)));
        }
    }
    // At the beginning, after five seconds, and after ten.
    assert_eq!(names, 3);
    for (index, (from, _)) in sent.iter().enumerate() {
        let second = sent[index..].iter().take_while(|(at, _)| at - from < 1_000);
        let bytes: u32 = second.map(|(_, bytes)| bytes).sum();
        assert!(bytes <= BURST + BYTES_PER_SECOND + 100, "{bytes}");
    }
    // When everything changes faster than it may be told, the last values still arrive, and
    // nothing wakes this without need.
    let mut now = begin + Duration::from_secs(20);
    let mut last = Vec::new();
    for step in 1..=50_u8 {
        *router.0.lock().unwrap() = outputs(f32::from(step) / 64.0);
        remote.session.notice();
        now += Duration::from_millis(10);
        while remote.next(&router, now).is_some() {}
    }
    let mut wakes = 0;
    while let Some(at) = remote.wakes_at() {
        wakes += 1;
        now = now.max(at);
        while let Some(packet) = remote.next(&router, now) {
            last.push(packet);
        }
    }
    let volume = message("/cassist/output/o7/volume", vec![Arg::Float(50.0 / 64.0)]);
    assert!(last.contains(&volume) && wakes < 3_000, "{wakes}");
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
    let _ = stream.write_all(&Framing::Size.wrap(&louder)).await;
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
}

#[tokio::test]
async fn tcp_answers_on_the_same_connection_in_the_same_way() {
    let (_, port) = serve_house(Access::Control, "127.0.0.1", 9).await;
    let mut held = Vec::new();
    for framing in [Framing::Size, Framing::Slip] {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let subscribe = framing.wrap(&message("/cassist/subscribe", vec![]));
        let volume = if framing == Framing::Size { 0.25 } else { 0.75 };
        let louder = framing.wrap(&message(VOLUME, vec![Arg::Float(volume)]));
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
        let ask = Framing::Size.wrap(&message("/cassist/state", vec![]));
        let _ = stream.write_all(&ask).await;
        if matches!(soon(stream.read(&mut [0; 4])).await, Ok(1..)) {
            held.push(stream);
        }
    }
    let mut one_more = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(!matches!(soon(one_more.read(&mut [0; 4])).await, Ok(1..)));
}
