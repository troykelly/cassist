// SPDX-License-Identifier: Apache-2.0
use super::*;
use std::sync::Mutex;

const NOW: u64 = 4_000_000_000 << 32;

struct House {
    state: Mutex<State>,
    done: Mutex<Vec<Command>>,
}

impl Router for House {
    fn state(&self) -> Arc<State> {
        Arc::new(self.state.lock().unwrap().clone())
    }
    fn apply(&self, command: Command) -> Result<(), &'static str> {
        if matches!(&command, Command::Connect { to, .. } if to == "bath") {
            return Err("output_busy");
        }
        self.done.lock().unwrap().push(command);
        Ok(())
    }
}

fn house() -> House {
    let input = |id: &str, is_player| Input {
        id: id.into(),
        name: id.to_uppercase(),
        state: "paused",
        is_player,
        title: Some("Song".into()),
    };
    let output = |id: &str, volume| Output {
        id: id.into(),
        name: id.to_uppercase(),
        is_available: true,
        volume,
    };
    let state = State {
        inputs: vec![input("player", true), input("line", false)],
        outputs: vec![output("bath", None), output("kitchen", Some(0.25))],
        groups: vec![Group {
            id: "house".into(),
            name: "House".into(),
            volume: Some(0.5),
        }],
        routes: vec![Route {
            from: "player".into(),
            to: "kitchen".into(),
            gain: -65,
            is_muted: false,
        }],
    };
    House {
        state: Mutex::new(state),
        done: Mutex::default(),
    }
}

fn session() -> Session {
    Session::new(Access::Control, false)
}

/// What came back, as `address value value`.
fn shown(answers: &[Vec<u8>]) -> Vec<String> {
    let show = |packet: &Vec<u8>| {
        let bundles = parse(packet).unwrap();
        let message = &bundles[0].messages[0];
        let values = message.args.iter().map(|arg| match arg {
            Arg::Text(text) => format!(" '{text}'"),
            Arg::Int(number) => format!(" {number}"),
            Arg::Float(number) => format!(" {number:?}"),
            other => format!(" {other:?}"),
        });
        message.address.to_owned() + &values.collect::<String>()
    };
    answers.iter().map(show).collect()
}

/// Sends one message, and gives what was done and what came back.
fn send(address: &str, args: &[Arg<'_>]) -> (Vec<Command>, Vec<String>) {
    let house = house();
    let args = args.to_vec();
    let packet = Message { address, args }.write();
    let answers = session().take(&packet, NOW, &house);
    let done = house.done.into_inner().unwrap();
    (done, shown(&answers))
}

fn refused(address: &str, args: &[Arg<'_>]) -> String {
    let (done, answers) = send(address, args);
    assert!(done.is_empty() && answers.len() == 1, "{answers:?}");
    let answer = answers[0].strip_prefix("/cassist/error ").unwrap();
    let reason = answer.strip_prefix(&format!("'{address}' ")).unwrap();
    reason.trim_matches('\'').to_owned()
}

#[test]
fn every_address_does_what_it_says() {
    let transport = |action| Command::Transport {
        input: "player".into(),
        action,
    };
    let route = || ("player".to_owned(), "kitchen".to_owned());
    let (from, to) = route();
    let gain = Command::Gain {
        from,
        to,
        gain: -123,
    };
    let (from, to) = route();
    let mute = Command::Mute {
        from,
        to,
        is_muted: true,
    };
    let (from, to) = route();
    let fade = Command::Fade {
        from,
        to,
        gain: 0,
        ms: 2_500,
    };
    let volume = |to: &str| Command::Volume {
        to: to.into(),
        volume: 0.5,
    };
    let sources = |from: &[&str]| Command::Sources {
        to: "bath".into(),
        from: from.iter().map(|id| id.to_string()).collect(),
    };
    let (one, half) = (Arg::Float(1.0), Arg::Float(0.5));
    let line = || Arg::Text("line".into());
    for (address, args, expected) in [
        (
            "/cassist/input/player/play",
            vec![],
            transport(Transport::Play),
        ),
        (
            "/cassist/input/player/pause",
            vec![one.clone()],
            transport(Transport::Pause),
        ),
        (
            "/cassist/input/player/next",
            vec![Arg::Int(1)],
            transport(Transport::Next),
        ),
        (
            "/cassist/input/player/previous",
            vec![Arg::Bool(true)],
            transport(Transport::Previous),
        ),
        (
            "/cassist/input/player/stop",
            vec![Arg::Bang],
            transport(Transport::Stop),
        ),
        (
            "/cassist/input/player/seek",
            vec![Arg::Double(61.5)],
            Command::Seek {
                input: "player".into(),
                ms: 61_500,
            },
        ),
        (
            "/cassist/output/kitchen/volume",
            vec![half.clone()],
            volume("kitchen"),
        ),
        ("/cassist/group/house/volume", vec![half], volume("house")),
        (
            "/cassist/output/bath/source",
            vec![line()],
            sources(&["line"]),
        ),
        (
            "/cassist/output/bath/source",
            vec![Arg::Text("".into())],
            sources(&[]),
        ),
        (
            "/cassist/route/player/kitchen/gain",
            vec![Arg::Float(-12.3)],
            gain,
        ),
        (
            "/cassist/route/player/kitchen/mute",
            vec![Arg::Int(1)],
            mute,
        ),
        (
            "/cassist/route/player/kitchen/fade",
            vec![Arg::Int(0), Arg::Float(2.5)],
            fade,
        ),
        (
            "/{cassist}/rout?/play*/kitchen/m*",
            vec![Arg::Int(0)],
            Command::Mute {
                from: "player".into(),
                to: "kitchen".into(),
                is_muted: false,
            },
        ),
        (
            "/cassist/route/line/kitchen/on",
            vec![one],
            Command::Connect {
                from: "line".into(),
                to: "kitchen".into(),
            },
        ),
        (
            "/cassist/route/player/kitchen/on",
            vec![Arg::Int(0)],
            Command::Disconnect {
                from: "player".into(),
                to: "kitchen".into(),
            },
        ),
    ] {
        assert_eq!(send(address, &args), (vec![expected], vec![]), "{address}");
    }
}

#[test]
fn what_is_wrong_is_refused_with_a_word() {
    let volume = "/cassist/output/kitchen/volume";
    // 40 is no volume. It must not become the loudest one.
    for wrong in [
        Arg::Int(40),
        Arg::Float(-0.1),
        Arg::Float(f32::NAN),
        Arg::Text("1".into()),
    ] {
        assert_eq!(refused(volume, &[wrong]), "value_invalid");
    }
    assert_eq!(refused(volume, &[]), "value_invalid");
    let gain = "/cassist/route/player/kitchen/gain";
    assert_eq!(refused(gain, &[Arg::Int(13)]), "value_invalid");
    let fade = "/cassist/route/player/kitchen/fade";
    assert_eq!(refused(fade, &[Arg::Int(1)]), "value_invalid");
    let source = "/cassist/output/bath/source";
    assert_eq!(refused(source, &[]), "value_invalid");
    for unknown in [
        "/",
        "/cassist",
        "/cassist/output/kitchen",
        "/cassist/output/cellar/volume",
        "/cassist/output/kitchen/address",
        "/cassist/output/kitchen/name",
        "/cassist/route/line/kitchen/gain",
        "/cassist/route/player/kitchen/other",
        // Neither has it.
        "/cassist/output/bath/volume",
        "/cassist/input/line/play",
        "/cassist/setup",
        "/other/output/kitchen/volume",
    ] {
        let reason = refused(unknown, &[Arg::Int(1)]);
        assert_eq!(reason, "address_unknown", "{unknown}");
    }
    let bath = "/cassist/route/line/bath/on";
    assert_eq!(refused(bath, &[Arg::Int(1)]), "output_busy");
    // Releasing a button does nothing, and is no mistake.
    let released = send("/cassist/input/player/next", &[Arg::Float(0.0)]);
    assert_eq!(released, (vec![], vec![]));
}

#[test]
fn a_pattern_reaches_all_that_match() {
    let (done, answers) = send("/cassist/{output,group}/*/volume", &[Arg::Int(0)]);
    let to: Vec<_> = done
        .iter()
        .map(|command| match command {
            Command::Volume { to, volume } if *volume == 0.0 => to.as_str(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!((to, answers.len()), (vec!["kitchen", "house"], 0));
    let house = house();
    let many = (0..MAX_MATCHES + 1).map(|index| Output {
        id: format!("o{index}"),
        name: String::new(),
        is_available: true,
        volume: Some(1.0),
    });
    house.state.lock().unwrap().outputs = many.collect();
    let packet = write("/cassist/output/*/volume", vec![Arg::Int(0)]);
    let answers = session().take(&packet, NOW, &house);
    assert!(shown(&answers)[0].ends_with("'too_many'"));
    assert!(house.done.into_inner().unwrap().is_empty());
}

#[test]
fn only_looking_is_only_looking() {
    let house = house();
    let mut session = Session::new(Access::View, true);
    let press =
        |session: &mut Session, address| shown(&session.take(&write(address, vec![]), NOW, &house));
    let refused = press(&mut session, "/cassist/input/player/play");
    assert_eq!(
        refused,
        ["/cassist/error '/cassist/input/player/play' 'not_allowed'"]
    );
    assert!(house.done.lock().unwrap().is_empty());
    let state = press(&mut session, "/cassist/state");
    assert!(state.contains(&"/cassist/input/player/title 'Song'".to_owned()));
    assert!(!session.wants_news());
}

#[test]
fn a_subscriber_gets_all_and_then_changes() {
    let house = house();
    let mut session = session();
    let packet = write("/cassist/subscribe", vec![]);
    let all = shown(&session.take(&packet, NOW, &house));
    // Without titles: nobody allowed them.
    let expected = [
        "/cassist/group/house/name 'House'",
        "/cassist/group/house/volume 0.5",
        "/cassist/input/line/name 'LINE'",
        "/cassist/input/line/playing 0",
        "/cassist/input/line/state 'paused'",
        "/cassist/input/player/name 'PLAYER'",
        "/cassist/input/player/playing 0",
        "/cassist/input/player/state 'paused'",
        "/cassist/output/bath/available 1",
        "/cassist/output/bath/name 'BATH'",
        "/cassist/output/bath/source ''",
        "/cassist/output/kitchen/available 1",
        "/cassist/output/kitchen/name 'KITCHEN'",
        "/cassist/output/kitchen/source 'player'",
        "/cassist/output/kitchen/volume 0.25",
        "/cassist/route/player/kitchen/gain -6.5",
        "/cassist/route/player/kitchen/mute 0",
        "/cassist/route/player/kitchen/on 1",
    ];
    assert_eq!(all, expected);
    assert!(session.news(&house).is_empty());
    {
        let mut state = house.state.lock().unwrap();
        state.outputs[1].volume = Some(0.75);
        state.inputs[0].title = None;
        state.routes.clear();
        state.inputs.pop();
    }
    let expected = [
        "/cassist/input/line/playing 0",
        "/cassist/input/line/state 'removed'",
        "/cassist/route/player/kitchen/on 0",
        "/cassist/output/kitchen/source ''",
        "/cassist/output/kitchen/volume 0.75",
    ];
    assert_eq!(shown(&session.news(&house)), expected);
    session.take(&write("/cassist/unsubscribe", vec![]), NOW, &house);
    house.state.lock().unwrap().outputs.clear();
    assert!(session.news(&house).is_empty() && !session.wants_news());
}

/// The address of a sender can be forged, so a small packet must not make a flood.
#[test]
fn one_packet_gets_the_state_once() {
    let house = house();
    let ask = |addresses: &[&str]| {
        let mut session = Session::new(Access::View, false);
        shown(&session.take(&bundle(1, addresses), NOW, &house))
    };
    let once = ask(&["/cassist/state"]);
    let (state, subscribe) = ("/cassist/state", "/cassist/subscribe");
    assert_eq!(ask(&[state, subscribe, state, subscribe]), once);
    let refused = ask(&["/cassist/input/player/play"; 100]);
    assert_eq!(refused.len(), 1);
}

fn bundle(time: u64, addresses: &[&str]) -> Vec<u8> {
    let mut bytes = b"#bundle\0".to_vec();
    bytes.extend(time.to_be_bytes());
    for address in addresses {
        let message = write(address, vec![]);
        bytes.extend((message.len() as u32).to_be_bytes());
        bytes.extend(message);
    }
    bytes
}

#[test]
fn a_bundle_waits_for_its_time() {
    let house = house();
    let mut session = session();
    let second = 1 << 32;
    let play = "/cassist/input/player/play";
    let stop = "/cassist/input/player/stop";
    let done = || house.done.lock().unwrap().len();
    let take = |session: &mut Session, time, addresses: &[&str]| {
        shown(&session.take(&bundle(time, addresses), NOW, &house))
    };
    assert!(take(&mut session, NOW + 2 * second, &[stop, play]).is_empty());
    assert!(take(&mut session, NOW + second, &[play]).is_empty());
    assert_eq!((done(), session.next_due()), (0, Some(NOW + second)));
    // What is late, or due now, does not wait.
    assert!(take(&mut session, NOW - second, &[play]).is_empty());
    assert_eq!(done(), 1);
    assert!(session.run_due(NOW + second, &house).is_empty());
    assert_eq!((done(), session.next_due()), (2, Some(NOW + 2 * second)));
    session.run_due(NOW + 5 * second, &house);
    assert_eq!((done(), session.next_due()), (4, None));
    // Neither for ever, nor without a limit.
    let far = take(&mut session, NOW + 61 * second, &[play]);
    assert_eq!(far, ["/cassist/error '' 'too_far_ahead'"]);
    let answers = (0..MAX_LATER + 1).map(|_| take(&mut session, NOW + 1, &[play]).len());
    assert_eq!(answers.sum::<usize>(), 1);
    // A blob keeps its place, now and later, so it is refused both times.
    let gain = Message {
        address: "/cassist/route/player/kitchen/gain",
        args: vec![Arg::Blob(b"1"), Arg::Int(0)],
    };
    let mut packet = bundle(NOW + second, &[]);
    packet.extend((gain.write().len() as u32).to_be_bytes());
    packet.extend(gain.write());
    let mut later = Session::new(Access::Control, false);
    assert!(later.take(&packet, NOW, &house).is_empty());
    let answers = later.run_due(NOW + second, &house);
    assert!(shown(&answers)[0].ends_with("'value_invalid'"));
    let answers = session.take(b"rubbish", NOW, &house);
    assert_eq!(shown(&answers), ["/cassist/error '' 'packet_invalid'"]);
}
