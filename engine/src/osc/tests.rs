// SPDX-License-Identifier: Apache-2.0
use super::*;

fn one(packet: &[u8]) -> Message<'_> {
    let mut bundles = parse(packet).unwrap();
    assert!(bundles.len() == 1 && bundles[0].messages.len() == 1);
    bundles.remove(0).messages.remove(0)
}

/// The two examples of the specification, byte for byte.
#[test]
fn messages_are_as_the_specification_says() {
    let first = b"/oscillator/4/frequency\0,f\0\0\x43\xdc\0\0";
    let message = Message {
        address: "/oscillator/4/frequency",
        args: vec![Arg::Float(440.0)],
    };
    assert_eq!(one(first), message);
    assert_eq!(message.write(), first);
    let second = b"/foo\0\0\0\0,iisff\0\0\0\0\x03\xe8\xff\xff\xff\xffhello\0\0\0\
        \x3f\x9d\xf3\xb6\x40\xb5\xb2\x2d";
    let message = Message {
        address: "/foo",
        args: vec![
            Arg::Int(1_000),
            Arg::Int(-1),
            Arg::Text("hello".into()),
            Arg::Float(1.234),
            Arg::Float(5.678),
        ],
    };
    assert_eq!(one(second), message);
    assert_eq!(message.write(), second);
}

#[test]
fn every_kind_of_argument_comes_back() {
    let message = Message {
        address: "/a",
        args: vec![
            Arg::Long(-5),
            Arg::Double(0.1),
            Arg::Blob(b"12345"),
            Arg::Blob(b""),
            Arg::Bool(true),
            Arg::Bool(false),
            Arg::Nil,
            Arg::Bang,
            Arg::Text("K\u{fc}che".into()),
            Arg::Text("".into()),
        ],
    };
    let packet = message.write();
    assert_eq!(packet.len() % 4, 0);
    assert_eq!(one(&packet), message);
    // Cut anywhere, it is broken, but harmless.
    for length in 1..packet.len() {
        assert!(parse(&packet[..length]).is_none_or(|bundles| bundles[0].messages[0] != message));
    }
    // Without types, as old programs do it.
    assert_eq!(one(b"/a\0\0").args, []);
    assert_eq!(parse(b"/a\0\0\0\0\0\x05"), None);
    let args = |count: usize| {
        let args = vec![Arg::Nil; count];
        parse(
            &Message {
                address: "/a",
                args,
            }
            .write(),
        )
        .is_some()
    };
    assert!(args(MAX_ARGS) && !args(MAX_ARGS + 1));
    // A kind that nobody knows, and a blob that says it is huge.
    assert_eq!(parse(b"/a\0\0,q\0\0"), None);
    assert_eq!(parse(b"/a\0\0,b\0\0\xff\xff\xff\xff"), None);
}

fn bundle(time: u64, elements: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = b"#bundle\0".to_vec();
    bytes.extend(time.to_be_bytes());
    for element in elements {
        bytes.extend((element.len() as u32).to_be_bytes());
        bytes.extend(element);
    }
    bytes
}

#[test]
fn bundles_keep_their_order() {
    let message = |address| Message {
        address,
        args: vec![],
    };
    let broken = b"/x\0\0,q\0\0".to_vec();
    let inner = bundle(7 << 32, &[message("/c").write()]);
    let packet = bundle(
        1,
        &[message("/a").write(), broken, inner, message("/b").write()],
    );
    let expected = [
        Bundle {
            time: None,
            messages: vec![message("/a")],
        },
        Bundle {
            time: Some(7 << 32),
            messages: vec![message("/c")],
        },
        Bundle {
            time: None,
            messages: vec![message("/b")],
        },
    ];
    assert_eq!(parse(&packet).unwrap(), expected);
    assert_eq!(parse(&packet[..packet.len() - 1]), None);
    // Nothing is due before the bundle around it, and the order stays.
    let inner = bundle(1, &[message("/c").write()]);
    let packet = bundle(9, &[message("/a").write(), inner, message("/b").write()]);
    let expected = [Bundle {
        time: Some(9),
        messages: vec![message("/a"), message("/c"), message("/b")],
    }];
    assert_eq!(parse(&packet).unwrap(), expected);
    let many = |count| parse(&bundle(1, &vec![message("/a").write(); count])).is_some();
    assert!(many(MAX_MESSAGES) && !many(MAX_MESSAGES + 1));
    let deep = (0..100).fold(bundle(1, &[]), |inner, _| bundle(1, &[inner]));
    assert_eq!(parse(&deep), None);
    assert_eq!(parse(b""), None);
    assert_eq!(parse(b"hello\0\0\0"), None);
}

#[test]
fn patterns_match_as_the_specification_says() {
    for (pattern, name, expected) in [
        ("volume", "volume", true),
        ("volume", "volum", false),
        ("volum", "volume", false),
        ("", "", true),
        ("*", "", true),
        ("*", "anything", true),
        ("v*e", "volume", true),
        ("v*x", "volume", false),
        ("*l*m*", "volume", true),
        ("vol?me", "volume", true),
        ("volume?", "volume", false),
        ("[a-c]1", "b1", true),
        ("[a-c]1", "d1", false),
        ("[c-a]1", "b1", true),
        ("[!a-c]1", "d1", true),
        ("[!a-c]1", "a1", false),
        ("[a-]", "-", true),
        ("[a!]", "!", true),
        ("[", "[", false),
        ("{one,two}3", "two3", true),
        ("{one,two}3", "three3", false),
        ("{a,ab}bc", "abbc", true),
        ("{a,ab}bc", "abc", true),
        ("{,a}b", "b", true),
        ("{a", "a", false),
    ] {
        assert_eq!(matches(pattern, name), expected, "{pattern} {name}");
    }
    // Would take for ever if it tried one way after the other.
    let name = "a".repeat(MAX_NAME);
    assert!(!matches(&format!("{}b", "*a".repeat(60)), &name));
    assert!(matches(&"*a".repeat(MAX_NAME), &name));
    assert!(!matches(&"*".repeat(MAX_PATTERN + 1), &name));
    assert!(!matches("*", &"a".repeat(MAX_NAME + 1)));
}

#[test]
fn packets_are_found_in_a_stream() {
    // With all bytes that have a meaning in SLIP.
    let packets: [&[u8]; 3] = [b"/a\0\0", &[0xc0, 0xdb, 0xdc, 0xdd], b"/b\0\0"];
    for framing in [Framing::Size, Framing::Slip] {
        let stream: Vec<u8> = packets
            .iter()
            .flat_map(|packet| framing.wrap(packet))
            .collect();
        for size in [1, 3, stream.len()] {
            let mut unwrapper = Unwrapper::default();
            let mut found = Vec::new();
            for part in stream.chunks(size) {
                let took = unwrapper.take(part, |packet| found.push(packet.to_vec()));
                assert_eq!(took, Ok(()));
            }
            assert_eq!(found, packets);
            assert_eq!(unwrapper.framing(), Some(framing));
        }
    }
    let take = |bytes: &[u8]| Unwrapper::default().take(bytes, |_| panic!("no packet"));
    assert_eq!(take(&[0, 1, 0, 0]), Err(Lost));
    assert_eq!(take(b"GET / HTTP/1.1\r\n"), Ok(()));
    assert_eq!(take(&vec![b'a'; MAX_PACKET + 1]), Err(Lost));
    assert_eq!(take(&[END, ESCAPE, b'a']), Err(Lost));
}
