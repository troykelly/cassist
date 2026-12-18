use cassist_engine::{
    fanout::{Config, Fanout, Profile, Scope},
    processing::{Domain, Format, Permission},
    rtp::{PackedError, PackedOutput, PackedPoll, Packet, RtpStart, L16},
};

const SCOPE: Scope = Scope {
    domain: Domain(4),
    permission: Permission(7),
};

fn setup(start: u64, depth: usize) -> (Fanout, Profile, Profile) {
    let profile = Profile::l16(&[0, 1]).unwrap();
    let swapped = Profile::l16(&[1, 0]).unwrap();
    (
        Fanout::new(
            Config {
                scope: SCOPE,
                format: Format {
                    rate: 48_000.try_into().unwrap(),
                    channels: 2,
                },
                max_frames: 1024,
                history_blocks: depth,
                max_subscribers: 16,
            },
            start,
            &[profile, swapped],
        )
        .unwrap(),
        profile,
        swapped,
    )
}
fn format() -> L16 {
    L16::new(96, 48_000, 2, 2).unwrap()
}
fn start(ssrc: u32) -> RtpStart {
    RtpStart {
        ssrc,
        sequence: u16::MAX,
        timestamp: u32::MAX,
    }
}

#[test]
fn shares_real_fanout_bytes_and_keeps_independent_header_state() {
    let (mut f, stereo, swapped) = setup(100, 2);
    let mut a = PackedOutput::join(&mut f, SCOPE, format(), stereo, start(1)).unwrap();
    let mut b = PackedOutput::join(&mut f, SCOPE, format(), stereo, start(2)).unwrap();
    let mut c = PackedOutput::join(&mut f, SCOPE, format(), swapped, start(3)).unwrap();
    let mut packets = Vec::new();
    let mut pointers = Vec::new();
    assert_eq!(
        f.publish(
            f.producer(),
            100,
            &[-1., 1., 0.5, -0.25, 0.75, -0.75, 0., 0.]
        )
        .unwrap()
        .encodes,
        2
    );
    for tx in [&mut a, &mut b, &mut c] {
        assert_eq!(
            tx.poll(&mut f, |parts| {
                pointers.push(parts.payload().as_ptr());
                packets.push([parts.header(), parts.payload()].concat());
                Ok(())
            })
            .unwrap(),
            PackedPoll::Block { packets: 2 }
        );
    }
    assert_eq!(pointers[..2], pointers[2..4]);
    assert_ne!(pointers[0], pointers[4]);
    for (i, bytes) in packets.iter().enumerate() {
        let p = Packet::parse(bytes).unwrap();
        assert_eq!(p.ssrc, (i / 2 + 1) as u32);
        assert_eq!(p.sequence, if i % 2 == 0 { u16::MAX } else { 0 });
        assert_eq!(p.timestamp, if i % 2 == 0 { u32::MAX } else { 1 });
    }
    assert_eq!(&packets[0][12..], &[0x80, 0, 0x7f, 0xff, 0x40, 0, 0xe0, 0]);
    assert_eq!(&packets[4][12..], &[0x7f, 0xff, 0x80, 0, 0xe0, 0, 0x40, 0]);
}

#[test]
fn joins_across_boundaries_but_drops_exact_short_final_tail() {
    let (mut f, stereo, _) = setup(9, 2);
    let mut tx = PackedOutput::join(&mut f, SCOPE, format(), stereo, start(1)).unwrap();
    f.publish(f.producer(), 9, &[0.25, -0.5]).unwrap();
    assert_eq!(
        tx.poll(&mut f, |_| panic!("short prefix")).unwrap(),
        PackedPoll::Block { packets: 0 }
    );
    f.publish(f.producer(), 10, &[0.5, 0.25, 0.75, 0.5])
        .unwrap();
    tx.drain(&mut f).unwrap();
    f.publish(f.producer(), 12, &[0.0; 4]).unwrap();
    assert_eq!(
        tx.poll(&mut f, |parts| {
            assert_eq!(parts.payload(), [0x20, 0, 0xc0, 0, 0x40, 0, 0x20, 0]);
            Ok(())
        })
        .unwrap(),
        PackedPoll::Block { packets: 1 }
    );
    assert_eq!(
        tx.poll(&mut f, |_| panic!("short tail")).unwrap(),
        PackedPoll::Drained {
            discarded: Some(11..12)
        }
    );
    assert_eq!(
        tx.poll(&mut f, |_| unreachable!()).unwrap(),
        PackedPoll::Closed
    );
    assert_eq!(f.subscribers(), 0);
}

#[test]
fn rejects_wrong_scope_and_producer_and_does_not_send_revoked_partial() {
    use cassist_engine::fanout::Error;
    let (mut f, profile, _) = setup(10, 2);
    let (mut other, _, _) = setup(10, 2);
    let wrong_scope = Scope {
        permission: Permission(9),
        ..SCOPE
    };
    assert!(matches!(
        PackedOutput::join(&mut f, wrong_scope, format(), profile, start(1)),
        Err(PackedError::Fanout(Error::Scope))
    ));
    assert_eq!(f.subscribers(), 0);
    let mut a = PackedOutput::join(&mut f, SCOPE, format(), profile, start(1)).unwrap();
    assert!(matches!(
        a.poll(&mut other, |_| unreachable!()),
        Err(PackedError::Fanout(Error::Producer))
    ));
    assert_eq!(a.abandon(&mut other), Err(Error::Producer));
    assert_eq!(
        a.poll(&mut f, |_| unreachable!()).unwrap(),
        PackedPoll::Empty
    );
    f.publish(f.producer(), 10, &[0.5; 2]).unwrap();
    assert_eq!(
        a.poll(&mut f, |_| unreachable!()).unwrap(),
        PackedPoll::Block { packets: 0 }
    );
    assert_eq!(a.abandon(&mut f).unwrap(), Some(10..11));
    assert_eq!(f.subscribers(), 0);
    assert_eq!(
        a.poll(&mut f, |_| unreachable!()).unwrap(),
        PackedPoll::Closed
    );
    let mut a = PackedOutput::join(&mut f, SCOPE, format(), profile, start(2)).unwrap();
    f.publish(f.producer(), 11, &[0.25; 2]).unwrap();
    assert_eq!(
        a.poll(&mut f, |_| unreachable!()).unwrap(),
        PackedPoll::Block { packets: 0 }
    );
    f.cancel();
    assert!(matches!(
        a.poll(&mut f, |_| unreachable!()),
        Err(PackedError::Fanout(Error::Closed))
    ));
    assert_eq!(
        a.poll(&mut f, |_| unreachable!()).unwrap(),
        PackedPoll::Closed
    );
}

#[test]
fn sink_failure_and_overwrite_retire_only_the_affected_subscription() {
    use std::io::{Error, ErrorKind};
    let (mut f, profile, _) = setup(10, 1);
    let mut a = PackedOutput::join(&mut f, SCOPE, format(), profile, start(1)).unwrap();
    let mut b = PackedOutput::join(&mut f, SCOPE, format(), profile, start(2)).unwrap();
    let mut c = PackedOutput::join(&mut f, SCOPE, format(), profile, start(3)).unwrap();
    f.publish(f.producer(), 10, &[0.25; 2]).unwrap();
    for tx in [&mut a, &mut b, &mut c] {
        assert_eq!(
            tx.poll(&mut f, |_| unreachable!()).unwrap(),
            PackedPoll::Block { packets: 0 }
        );
    }
    f.publish(f.producer(), 11, &[0.5; 8]).unwrap();
    let mut calls = 0;
    let result = a.poll(&mut f, |_| {
        calls += 1;
        Err(Error::from(ErrorKind::WouldBlock))
    });
    assert!(
        matches!(result, Err(PackedError::Delivery { undelivered, cause }) if undelivered == (10..15) && cause.kind() == ErrorKind::WouldBlock)
    );
    assert_eq!(calls, 1);
    assert_eq!(f.subscribers(), 2);
    assert_eq!(
        b.poll(&mut f, |_| Ok(())).unwrap(),
        PackedPoll::Block { packets: 2 }
    );
    f.publish(f.producer(), 15, &[0.75; 2]).unwrap();
    assert_eq!(
        c.poll(&mut f, |_| unreachable!()).unwrap(),
        PackedPoll::Resync {
            expected: 11,
            live: 16,
            discarded: Some(10..11)
        }
    );
    assert_eq!(f.subscribers(), 1);
    assert_eq!(
        b.poll(&mut f, |parts| {
            let p = [parts.header(), parts.payload()].concat();
            let p = Packet::parse(&p).unwrap();
            assert_eq!((p.ssrc, p.sequence, p.timestamp), (2, 1, 3));
            Ok(())
        })
        .unwrap(),
        PackedPoll::Block { packets: 1 }
    );
    assert_eq!(b.abandon(&mut f).unwrap(), None);
    assert_eq!(f.subscribers(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn packed_fanout_reaches_receiver_on_ttl_zero_multicast() {
    use cassist_engine::rtp::{Group, Interface, Playout, Receive, Receiver};
    use std::{
        net::{Ipv4Addr, UdpSocket},
        thread,
        time::{Duration, Instant},
    };
    let addr = Ipv4Addr::new(239, 255, 255, 101);
    let reservation = UdpSocket::bind((addr, 0)).unwrap();
    let group = Group::new(
        reservation.local_addr().unwrap(),
        Interface::V4(Ipv4Addr::LOCALHOST),
    )
    .unwrap();
    drop(reservation);
    let sender = group
        .sender((Ipv4Addr::LOCALHOST, 0).into(), 0, true)
        .unwrap();
    let mut ingress = group.join(sender.local_addr().unwrap()).unwrap();
    let (mut f, _, profile) = setup(10, 2);
    let mut tx = PackedOutput::join(&mut f, SCOPE, format(), profile, start(7)).unwrap();
    let mut rx = Receiver::new(format(), 4, Some(7)).unwrap();
    let input = [0.25, -0.5, 0.75, -0.125];
    f.publish(f.producer(), 10, &input).unwrap();
    assert_eq!(
        tx.poll(&mut f, |p| sender.send_packed(p)).unwrap(),
        PackedPoll::Block { packets: 1 }
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match ingress.receive(&mut rx).unwrap() {
            Receive::Accepted => break,
            Receive::Idle => {
                assert!(Instant::now() < deadline, "TTL-zero loopback timed out");
                thread::yield_now();
            }
            other => panic!("{other:?}"),
        }
    }
    let mut decoded = [0.0; 4];
    assert_eq!(rx.pull(&mut decoded).unwrap(), Playout::Audio);
    assert_eq!(decoded, [-0.5, 0.25, -0.125, 0.75]);
    assert_eq!(rx.pull(&mut decoded).unwrap(), Playout::Silence);
    assert_eq!(tx.abandon(&mut f).unwrap(), None);
    assert_eq!(f.subscribers(), 0);
}

#[test]
#[ignore = "manual release-profile cost matrix"]
fn measure_packed_fanout_rtp() {
    use cassist_engine::rtp::Packetizer;
    use std::{hint::black_box, time::Instant};
    const BLOCKS: u64 = 20_000;
    const FRAMES: u64 = 480;
    let wire = L16::new(96, 48_000, 2, 240).unwrap();
    let mut pcm = [0.0; 960];
    for (i, sample) in pcm.iter_mut().enumerate() {
        *sample = (i as f32 - 480.0) / 512.0;
    }
    // The isolation baseline must honor channel maps too. Pre-map here, outside
    // timing, so baseline CPU cost omits its extra map pass.
    let mut reversed = pcm;
    for pair in reversed.as_chunks_mut::<2>().0 {
        pair.swap(0, 1);
    }
    for (sinks, profiles) in [(1, 1), (2, 1), (16, 1), (2, 2), (16, 2)] {
        let mut baseline = [0.0; 5];
        let mut packed = [0.0; 5];
        for repeat in 0..5 {
            for use_packed in [repeat % 2 == 0, repeat % 2 != 0] {
                let (mut f, direct, swap) = setup(0, 2);
                let mut outputs = (0..sinks)
                    .map(|i| {
                        PackedOutput::join(
                            &mut f,
                            SCOPE,
                            wire,
                            if i % profiles == 0 { direct } else { swap },
                            start(i + 1),
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                let mut isolated = (0..sinks)
                    .map(|i| Packetizer::new(wire, 0, start(i + 1)))
                    .collect::<Vec<_>>();
                let mut bytes = 0;
                let mut encodes = 0;
                let t = Instant::now();
                for block in 0..BLOCKS {
                    let frame = block * FRAMES;
                    if use_packed {
                        let stat = f.publish(f.producer(), frame, black_box(&pcm)).unwrap();
                        encodes += stat.encodes;
                        for tx in &mut outputs {
                            tx.poll(&mut f, |packet| {
                                bytes += black_box(packet.header()).len()
                                    + black_box(packet.payload()).len();
                                Ok(())
                            })
                            .unwrap();
                        }
                    } else {
                        for (i, tx) in isolated.iter_mut().enumerate() {
                            let input = if (i as u32).is_multiple_of(profiles) {
                                &pcm
                            } else {
                                &reversed
                            };
                            tx.push(frame..frame + FRAMES, black_box(input), |packet| {
                                bytes += black_box(packet).len();
                            })
                            .unwrap();
                        }
                    }
                }
                let elapsed = t.elapsed().as_nanos() as f64 / BLOCKS as f64;
                assert_eq!(bytes, BLOCKS as usize * sinks as usize * 2 * (12 + 960));
                if use_packed {
                    assert_eq!(encodes, BLOCKS as usize * profiles as usize);
                    packed[repeat] = elapsed;
                } else {
                    baseline[repeat] = elapsed;
                }
            }
        }
        baseline.sort_by(f64::total_cmp);
        packed.sort_by(f64::total_cmp);
        println!(
            "sinks={sinks} profiles={profiles}: isolated {:.1} ns/block, packed {:.1} ns/block",
            baseline[2], packed[2]
        );
    }
}
