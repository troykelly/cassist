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

#[test]
fn only_a_packet_socket_is_accepted() {
    let other = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    assert!(Socket::from_open(other.into(), 1, 0x88b6).is_err());
    let file = std::fs::File::open("/dev/null").unwrap();
    assert!(Socket::from_open(file.into(), 1, 0x88b6).is_err());
}

/// The second half of the next test, in a process without any right.
#[test]
#[ignore = "started by another test"]
fn helper_without_rights() {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    assert!(status.contains("CapEff:\t0000000000000000"), "{status}");
    assert!(Socket::open("raw-a", 0x88b6).is_err());
    let input = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    let interface = std::env::var("RAW_INTERFACE").unwrap().parse().unwrap();
    let copy = || input.try_clone().unwrap();
    assert!(Socket::from_open(copy(), interface + 1, 0x88b6).is_err());
    assert!(Socket::from_open(copy(), interface, 0x22f0).is_err());
    let socket = Socket::from_open(input, interface, 0x88b6).unwrap();
    socket.set_timeout(Duration::from_secs(5)).unwrap();
    let mut into = [0; 100];
    let got = socket.receive(&mut into).unwrap().unwrap();
    let back = frame(got.source, socket.mac(), &[0x88, 0xb6], &into[..got.length]);
    socket.send(&back).unwrap();
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b, and setpriv"]
fn a_finished_socket_needs_no_right() {
    let drop_rights = [
        "setpriv",
        "--bounding-set=-all",
        "--inh-caps=-all",
        "--ambient-caps=-all",
        "--no-new-privs",
        "--",
    ];
    answers_from(&drop_rights);
    // The same from a network of its own, in which the interface does not exist.
    answers_from(&[&["unshare", "--net"], &drop_rights[..]].concat());
}

fn answers_from(wrapper: &[&str]) {
    let far = Socket::open("raw-b", 0x88b6).unwrap();
    far.set_timeout(Duration::from_millis(500)).unwrap();
    let opened = Socket::open("raw-a", 0x88b6).unwrap();
    let to = opened.mac();
    let mut helper = std::process::Command::new(wrapper[0])
        .args(&wrapper[1..])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "tests::helper_without_rights", "--ignored"])
        .env("RAW_INTERFACE", opened.interface().to_string())
        // The only copy goes to the helper.
        .stdin(OwnedFd::from(opened))
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut into = [0; 100];
    let answered = (0..20).any(|_| {
        far.send(&frame(to, far.mac(), &[0x88, 0xb6], &[5; 50]))
            .unwrap();
        far.receive(&mut into).unwrap().is_some()
    });
    assert!(helper.wait().unwrap().success());
    assert!(answered);
    assert_eq!(into[..50], [5; 50]);
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn a_short_buffer_for_a_sent_frame_is_an_error_and_not_silence() {
    let sender = Socket::open("raw-a", 0x88b9).unwrap();
    sender.set_stamps(false).unwrap();
    let whole = frame([0xff; 6], sender.mac(), &[0x88, 0xb9], &[1; 50]);
    let mut into = [0; 100];
    let found = (0..100).any(|_| {
        sender.send(&whole).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        match sender.sent(&mut into[..20]) {
            Err(error) => error.kind() == io::ErrorKind::InvalidInput,
            Ok(sent) => {
                assert_eq!(sent, None);
                false
            }
        }
    });
    assert!(found);
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn a_socket_gets_only_its_stream_or_only_control() {
    const OTHER: Mac = [0x91, 0xe0, 0xf0, 0, 0x12, 0x35];
    let stream = Frames {
        protocol: 0x88ba,
        destination: Some(GROUP),
        first: None,
    };
    let control = Frames {
        protocol: 0x88ba,
        destination: None,
        first: Some((0x80, 0x80)),
    };
    let sender = Socket::open("raw-a", 0x88ba).unwrap();
    let [one, two] = [stream, control].map(|frames| {
        let socket = Socket::open("raw-b", frames).unwrap();
        socket.set_timeout(Duration::from_millis(100)).unwrap();
        socket.join(GROUP).unwrap();
        socket.join(OTHER).unwrap();
        socket
    });
    for (to, first) in [(GROUP, 2), (OTHER, 2), (OTHER, 0xfa), (GROUP, 0xfc)] {
        let whole = frame(to, sender.mac(), &[0x88, 0xba], &[first; 50]);
        sender.send(&whole).unwrap();
    }
    let hear = |socket: &Socket| {
        let mut into = [0; 100];
        let next = || socket.receive(&mut into).unwrap().map(|_| into[0]);
        std::iter::from_fn(next).collect::<Vec<_>>()
    };
    // Both have the last one, so none is on its way any more, and `three` cannot hear it.
    assert_eq!(hear(&one), [2, 0xfc]);
    assert_eq!(hear(&two), [0xfa, 0xfc]);
    let both = Frames {
        destination: Some(GROUP),
        ..control
    };
    let three = Socket::open("raw-b", both).unwrap();
    three.set_timeout(Duration::from_millis(100)).unwrap();
    for (to, first) in [(GROUP, 2), (OTHER, 0xfa), (GROUP, 0xfb)] {
        let whole = frame(to, sender.mac(), &[0x88, 0xba], &[first; 50]);
        sender.send(&whole).unwrap();
    }
    assert_eq!(hear(&three), [0xfb]);
    assert_eq!(hear(&one), [2, 0xfb]);
    assert_eq!(hear(&two), [0xfa, 0xfb]);
    // The check tells them apart too.
    let interface = one.interface();
    let copy = || one.as_fd().try_clone_to_owned().unwrap();
    assert!(Socket::from_open(copy(), interface, stream).is_ok());
    for wrong in [
        control,
        0x88ba.into(),
        Frames {
            destination: Some(OTHER),
            ..stream
        },
    ] {
        assert!(Socket::from_open(copy(), interface, wrong).is_err());
    }
}

/// Whoever makes the socket can prepare it, so that it only looks like one of ours.
#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn a_prepared_socket_is_refused_or_harmless() {
    let sender = Socket::open("raw-a", 0x88bb).unwrap();
    let make = || Socket::open("raw-b", 0x88bb).unwrap();
    let interface = make().interface();
    let again = |socket: Socket| Socket::from_open(socket.into(), interface, 0x88bb);
    assert!(again(make()).is_ok());
    for (name, value) in [
        (libc::PACKET_VNET_HDR, 1),
        (libc::PACKET_AUXDATA, 0),
        (libc::PACKET_IGNORE_OUTGOING, 0),
    ] {
        let socket = make();
        set(&socket.fd, libc::SOL_PACKET, name, &(value as c_int)).unwrap();
        assert!(again(socket).is_err(), "{name}");
    }
    let socket = make();
    // SAFETY: only sets a flag of an open descriptor.
    check(unsafe { libc::fcntl(socket.fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }).unwrap();
    assert!(again(socket).is_err());

    // Bound to one protocol: it would lose the tags.
    let socket = make();
    let index = c_int::try_from(interface).unwrap();
    // SAFETY: a plain C struct of integers, for which all zeroes is a value.
    let mut narrow: libc::sockaddr_ll = unsafe { zeroed() };
    narrow.sll_family = libc::AF_PACKET as u16;
    narrow.sll_protocol = 0x88bb_u16.to_be();
    narrow.sll_ifindex = index;
    let size = size_of::<libc::sockaddr_ll>() as libc::socklen_t;
    // SAFETY: the pointer and the size describe `narrow`.
    let bound = unsafe { libc::bind(socket.fd.as_raw_fd(), (&raw const narrow).cast(), size) };
    check(bound).unwrap();
    assert!(again(socket).is_err());
    // In a group that shares the frames.
    let socket = make();
    set(&socket.fd, libc::SOL_PACKET, libc::PACKET_FANOUT, &7).unwrap();
    assert!(again(socket).is_err());

    // Frames that came before the filter: the kernel leaves them in the queue.
    let index = c_int::try_from(interface).unwrap();
    // SAFETY: no pointers; the new descriptor is owned by nobody else.
    let fd = unsafe {
        let kind = libc::SOCK_RAW | libc::SOCK_CLOEXEC;
        let all = c_int::from((libc::ETH_P_ALL as u16).to_be());
        OwnedFd::from_raw_fd(check(libc::socket(libc::AF_PACKET, kind, all)).unwrap())
    };
    // SAFETY: a plain C struct of integers, for which all zeroes is a value.
    let mut address: libc::sockaddr_ll = unsafe { zeroed() };
    address.sll_family = libc::AF_PACKET as u16;
    address.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
    address.sll_ifindex = index;
    let size = size_of::<libc::sockaddr_ll>() as libc::socklen_t;
    // SAFETY: the pointer and the size describe `address`.
    check(unsafe { libc::bind(fd.as_raw_fd(), (&raw const address).cast(), size) }).unwrap();
    let foreign = frame([0xff; 6], sender.mac(), &[0x88, 0xbc], &[1; 50]);
    let ours = frame([0xff; 6], sender.mac(), &[0x88, 0xbb], &[2; 50]);
    sender.send(&foreign).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    only(&fd, &0x88bb.into()).unwrap();
    set(&fd, libc::SOL_SOCKET, libc::SO_LOCK_FILTER, &1).unwrap();
    set(&fd, libc::SOL_PACKET, libc::PACKET_IGNORE_OUTGOING, &1).unwrap();
    set(&fd, libc::SOL_PACKET, libc::PACKET_AUXDATA, &1).unwrap();
    let socket = Socket::from_open(fd, interface, 0x88bb).unwrap();
    socket.set_timeout(Duration::from_millis(20)).unwrap();
    sender.send(&ours).unwrap();
    let mut into = [0; 100];
    let heard: Vec<_> = (0..200)
        .filter_map(|_| socket.receive(&mut into).unwrap().map(|_| into[0]))
        .take(1)
        .collect();
    assert_eq!(heard, [2]);
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn the_shortest_time_limit_ends() {
    let socket = Socket::open("raw-b", 0x88bd).unwrap();
    // Would wait for ever.
    socket.set_timeout(Duration::ZERO).unwrap();
    assert_eq!(socket.receive_now(&mut [0; 100]).unwrap(), Next::Nothing);
    socket.set_timeout(Duration::from_nanos(1)).unwrap();
    assert_eq!(socket.receive(&mut [0; 100]).unwrap(), None);
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn each_call_takes_one_frame_and_tells_a_lost_one() {
    let sender = Socket::open("raw-a", 0x88be).unwrap();
    let receiver = Socket::open("raw-b", 0x88be).unwrap();
    for (length, first) in [(200, 1), (50, 2), (200, 3), (200, 4), (50, 5)] {
        let whole = frame([0xff; 6], sender.mac(), &[0x88, 0xbe], &vec![first; length]);
        sender.send(&whole).unwrap();
    }
    std::thread::sleep(Duration::from_millis(50));
    let mut into = [0; 100];
    let mut next = || match receiver.receive_now(&mut into).unwrap() {
        Next::Frame(frame) => Some((frame.length, into[0])),
        Next::Lost => Some((0, 0)),
        Next::Nothing => None,
    };
    let lost = Some((0, 0));
    let expected = [lost, Some((50, 2)), lost, lost, Some((50, 5)), None, None];
    assert_eq!(expected.map(|_| next()), expected);
}

/// Opens a socket with its right, hands it over standard input, and ends.
#[test]
#[ignore = "started by another test"]
fn helper_that_opens() {
    let socket = Socket::open("raw-a", 0x88b7).unwrap();
    send_descriptor(std::io::stdin(), socket.as_fd()).unwrap();
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn a_socket_outlives_the_process_that_opened_it() {
    let (near, far) = std::os::unix::net::UnixStream::pair().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::helper_that_opens", "--ignored"])
        .stdin(OwnedFd::from(far))
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let interface = Socket::open("raw-a", 0x88b7).unwrap().interface();
    let socket = Socket::from_open(receive_descriptor(&near).unwrap(), interface, 0x88b7).unwrap();
    socket.set_timeout(Duration::from_millis(500)).unwrap();
    let other = Socket::open("raw-b", 0x88b7).unwrap();
    other.set_timeout(Duration::from_millis(500)).unwrap();
    let mut into = [0; 100];
    for (from, to) in [(&other, &socket), (&socket, &other)] {
        let whole = frame(to.mac(), from.mac(), &[0x88, 0xb7], &[4; 50]);
        from.send(&whole).unwrap();
        assert_eq!(to.receive(&mut into).unwrap().unwrap().length, 50);
    }
}

#[test]
#[ignore = "needs a network namespace with raw-a and raw-b"]
fn what_nobody_reads_is_kept_or_counted() {
    let sender = Socket::open("raw-a", 0x88f8).unwrap();
    let receiver = Socket::open("raw-b", 0x88f8).unwrap();
    let whole = frame(receiver.mac(), sender.mac(), &[0x88, 0xf8], &[1; 216]);
    let mut into = [0; 216];
    // Few frames: another test hears all that is on these interfaces, and keeps only 240.
    let mut fill = |frames: u32| {
        for _ in 0..frames {
            sender.send(&whole).unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
        let mut kept = 0;
        while receiver.receive_now(&mut into).unwrap() != Next::Nothing {
            kept += 1;
        }
        (kept, receiver.dropped().unwrap())
    };
    let small = receiver.set_room(10).unwrap();
    assert!((10..30).contains(&small), "{small}");
    let (kept, dropped) = fill(40);
    assert!(kept as usize >= small, "{kept}");
    assert!(dropped > 0);
    assert_eq!((kept + dropped, receiver.dropped().unwrap()), (40, 0));
    assert!(receiver.set_room(100).unwrap() >= 100);
    assert_eq!(fill(40), (40, 0));
    // More than the kernel allows is no error, but the answer says what there is.
    let most = receiver.set_room(usize::MAX).unwrap();
    assert!((100..usize::MAX).contains(&most), "{most}");
}
