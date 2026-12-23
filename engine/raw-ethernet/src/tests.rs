// SPDX-License-Identifier: Apache-2.0
//! Needs a network namespace of its own with two joined interfaces, `raw-a` and `raw-b`:
//!
//! ```sh
//! unshare --user --map-root-user --net sh -c 'ip link add raw-a type veth peer name raw-b &&
//!   ip link set raw-a up && ip link set raw-b up && exec "$0" --ignored' TEST_PROGRAM
//! ```
use super::*;

const GROUP: Mac = [0x91, 0xe0, 0xf0, 0, 0x12, 0x34];

fn frame(to: Mac, from: Mac, middle: &[u8], payload: &[u8]) -> Vec<u8> {
    [&to[..], &from, middle, payload].concat()
}

#[test]
fn a_name_that_is_none_is_refused() {
    assert!(Socket::open("a\0b", 0x22f0).is_err());
    assert!(Socket::open("no-such-one", 0x22f0).is_err());
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn frames_tags_groups_and_protocols() {
    let sender = Socket::open("raw-a", 0x22f0).unwrap();
    let receiver = Socket::open("raw-b", 0x22f0).unwrap();
    assert_ne!(sender.mac(), receiver.mac());
    receiver.set_timeout(Duration::from_millis(200)).unwrap();
    sender.set_priority(3).unwrap();
    receiver.join(GROUP).unwrap();
    let (from, body) = (sender.mac(), [7u8; 60]);

    let mut into = [0; 60];
    // Another protocol first: it must not arrive at all.
    sender
        .send(&frame(GROUP, from, &[0x88, 0xb5], &body))
        .unwrap();
    let tagged = [0x81, 0x00, 0x60, 0x02, 0x22, 0xf0];
    sender.send(&frame(GROUP, from, &tagged, &body)).unwrap();
    let got = receiver.receive(&mut into).unwrap().unwrap();
    let expected = Received {
        destination: GROUP,
        source: from,
        length: 60,
        vlan: Some(0x6002),
        stamp: None,
    };
    assert_eq!((got, into), (expected, body));

    sender
        .send(&frame(receiver.mac(), from, &[0x22, 0xf0], &body))
        .unwrap();
    let got = receiver.receive(&mut into).unwrap().unwrap();
    assert_eq!((got.destination, got.vlan), (receiver.mac(), None));

    // Too long for the buffer: refused as a whole.
    sender
        .send(&frame(GROUP, from, &[0x22, 0xf0], &[1; 61]))
        .unwrap();
    assert_eq!(receiver.receive(&mut into).unwrap(), None);
    // Nothing more is there, and the sender did not hear itself.
    assert_eq!(receiver.receive(&mut into).unwrap(), None);
    sender.set_timeout(Duration::from_millis(50)).unwrap();
    assert_eq!(sender.receive(&mut into).unwrap(), None);
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn both_ends_get_the_time_of_a_frame() {
    // Another protocol than in the other test, which can run at the same time.
    let sender = Socket::open("raw-a", 0x88f7).unwrap();
    let receiver = Socket::open("raw-b", 0x88f7).unwrap();
    receiver.set_timeout(Duration::from_millis(200)).unwrap();
    sender.set_stamps(false).unwrap();
    receiver.set_stamps(false).unwrap();
    let mut into = [0; 100];
    assert_eq!(sender.sent(&mut into).unwrap(), None);

    // The kernel begins in the background.
    let warm = frame(receiver.mac(), sender.mac(), &[0x88, 0xf7], &[9; 50]);
    let ready = (0..100).any(|_| {
        sender.send(&warm).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        while sender.sent(&mut into).unwrap().is_some() {}
        let got = receiver.receive(&mut into).unwrap().unwrap();
        got.stamp.is_some()
    });
    assert!(ready);

    let now = || {
        std::time::SystemTime::UNIX_EPOCH
            .elapsed()
            .unwrap()
            .as_nanos() as u64
    };
    let before = now();
    for number in 0..3 {
        let whole = frame(receiver.mac(), sender.mac(), &[0x88, 0xf7], &[number; 50]);
        sender.send(&whole).unwrap();
        let got = receiver.receive(&mut into).unwrap().unwrap();
        let (length, sent) = sender.sent(&mut into).unwrap().unwrap();
        assert_eq!(into[..length], whole);
        let received = got.stamp.unwrap();
        assert!(!sent.card && !received.card);
        assert!(before <= sent.ns && sent.ns <= received.ns && received.ns <= now());
    }
    assert_eq!(sender.sent(&mut into).unwrap(), None);
}
