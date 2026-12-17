use cassist_engine::rtp::{Packet, Packetizer, Playout, Receiver, RtpStart, L16, MAX_DATAGRAM};

fn format() -> L16 {
    L16::new(96, 48_000, 2, 1).unwrap()
}

#[test]
fn wire_encoding_matches_known_bytes_and_accepts_rtp_options() {
    let mut sender = Packetizer::new(
        format(),
        10,
        RtpStart {
            ssrc: 0x11223344,
            sequence: 0xfffe,
            timestamp: 0xffff_fffe,
        },
    );
    let golden = [
        0x80, 96, 0xff, 0xfe, 0xff, 0xff, 0xff, 0xfe, 0x11, 0x22, 0x33, 0x44, 0x80, 0, 0x40, 0,
    ];
    sender
        .push(10..11, &[-1.0, 0.5], |bytes| assert_eq!(bytes, golden))
        .unwrap();
    let mut options = golden[..12].to_vec();
    options[0] = 0xb1;
    options.extend_from_slice(&[0, 0, 0, 1, 0xbe, 0xde, 0, 1, 0xaa, 0, 0, 0]);
    options.extend_from_slice(&[0x80, 0, 0x40, 0, 0, 2]);
    let parsed = Packet::parse(&options).unwrap();
    assert_eq!(parsed.payload, &golden[12..]);
    options[19] = 0xff;
    assert!(Packet::parse(&options).is_err());
    assert!(Packet::parse(&[0; MAX_DATAGRAM + 1]).is_err());
}

#[test]
fn reorders_wraps_and_conceals_at_the_caller_deadline() {
    use cassist_engine::rtp::Error;
    let mut sender = Packetizer::new(
        format(),
        10,
        RtpStart {
            ssrc: 1,
            sequence: 0xfffe,
            timestamp: 0xffff_fffe,
        },
    );
    let mut packets = Vec::new();
    let values = [0.125, 0.25, 0.375, 0.5, 0.625];
    let samples = values.map(|sample| [sample; 2]).concat();
    sender
        .push(10..15, &samples, |bytes| packets.push(bytes.to_vec()))
        .unwrap();
    let mut receiver = Receiver::new(format(), 3, Some(1)).unwrap();
    let mut forged = packets[0].clone();
    forged[11] = 2;
    assert_eq!(receiver.insert(&forged), Err(Error::ForeignSource));
    receiver.insert(&packets[0]).unwrap();
    let mut wrong_timestamp = packets[1].clone();
    wrong_timestamp[7] = 0;
    assert_eq!(receiver.insert(&wrong_timestamp), Err(Error::Timestamp));
    for i in [2, 1] {
        assert!(receiver.insert(&packets[i]).is_ok());
    }
    assert_eq!(receiver.insert(&packets[1]), Err(Error::Duplicate));
    assert_eq!(receiver.insert(&packets[4]), Err(Error::ResyncRequired));
    let mut pcm = [0.0; 2];
    for value in &values[..3] {
        assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
        assert_eq!(pcm, [*value; 2]);
    }
    assert!(receiver.insert(&packets[4]).is_ok());
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    assert_eq!(pcm, [0.0; 2]);
    assert!(receiver.insert(&packets[3]).is_err());
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
    assert_eq!(pcm, [values[4]; 2]);
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    receiver.rejoin();
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    assert!(receiver.insert(&packets[4]).is_ok());
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
}

#[test]
fn preroll_recovers_reorder_across_both_wraps() {
    let mut sender = Packetizer::new(
        format(),
        0,
        RtpStart {
            ssrc: 5,
            sequence: u16::MAX - 1,
            timestamp: u32::MAX - 1,
        },
    );
    let mut packets = Vec::new();
    let samples = [0.125, 0.25, 0.375, 0.5];
    sender
        .push(0..4, &samples.map(|sample| [sample; 2]).concat(), |bytes| {
            packets.push(bytes.to_vec())
        })
        .unwrap();
    let mut receiver = Receiver::new(format(), 4, Some(5)).unwrap();
    for i in [2, 0, 1, 3] {
        receiver.insert(&packets[i]).unwrap();
    }
    let mut pcm = [0.0; 2];
    for value in samples {
        assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
        assert_eq!(pcm, [value; 2]);
    }
}

#[test]
fn sustained_window_overflow_signals_rejoin_without_advancing_playout() {
    use cassist_engine::rtp::Error;
    let mut sender = Packetizer::new(
        format(),
        0,
        RtpStart {
            ssrc: 5,
            sequence: 1,
            timestamp: 99,
        },
    );
    let mut packets = Vec::new();
    let samples = [0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875];
    sender
        .push(0..7, &samples.map(|sample| [sample; 2]).concat(), |bytes| {
            packets.push(bytes.to_vec())
        })
        .unwrap();
    let mut receiver = Receiver::new(format(), 4, Some(5)).unwrap();
    for packet in &packets[..4] {
        receiver.insert(packet).unwrap();
    }
    let mut pcm = [0.0; 2];
    for (i, packet) in packets[4..6].iter().enumerate() {
        assert_eq!(receiver.insert(packet), Err(Error::ResyncRequired));
        assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
        assert_eq!(pcm, [samples[i]; 2]);
    }
    receiver.rejoin();
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    receiver.insert(&packets[6]).unwrap();
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
    assert_eq!(pcm, [samples[6]; 2]);
}

#[test]
fn positive_full_scale_and_overload_saturate_without_sign_wrap() {
    let mut sender = Packetizer::new(
        format(),
        0,
        RtpStart {
            ssrc: 5,
            sequence: 1,
            timestamp: 99,
        },
    );
    sender
        .push(0..1, &[1.0, 3.0], |bytes| {
            assert_eq!(&bytes[12..], &[0x7f, 0xff, 0x7f, 0xff])
        })
        .unwrap();
}

#[test]
fn adapts_programme_ranges_across_render_boundaries_and_loss() {
    use cassist_engine::{Config, Input, Programme};

    let new_programme = |start| {
        Programme::new(
            Config {
                sample_rate: 48_000.try_into().unwrap(),
                channels: 2.try_into().unwrap(),
                max_block_frames: 4.try_into().unwrap(),
                history_blocks: 4.try_into().unwrap(),
                max_receivers: 1.try_into().unwrap(),
            },
            start,
        )
        .unwrap()
    };
    let mut source = new_programme(400);
    let mut sink = new_programme(900);
    let format = L16::new(96, 48_000, 2, 2).unwrap();
    let start = RtpStart {
        ssrc: 5,
        sequence: 4,
        timestamp: 42,
    };
    assert!(
        Packetizer::for_programme(L16::new(11, 44_100, 1, 2).unwrap(), &source, start).is_err()
    );
    let mut sender = Packetizer::for_programme(format, &source, start).unwrap();
    let mut receiver = Receiver::new(format, 4, Some(5)).unwrap();
    let mut single = [0.0; 2];
    let epoch = source.select(0).unwrap();
    let range = source
        .render(
            Some(Input {
                epoch,
                start_frame: 0,
                samples: &[0.75, -0.5],
            }),
            &mut single,
        )
        .unwrap();
    sender
        .push(range, &single, |_| panic!("premature packet"))
        .unwrap();
    assert!(sender
        .push(402..403, &single, |_| panic!("invalid range"))
        .is_err());
    let range = source.render(None, &mut single).unwrap();
    sender
        .push(range, &single, |packet| {
            assert_eq!(Packet::parse(packet).unwrap().timestamp, 42);
            receiver.insert(packet).unwrap();
        })
        .unwrap();
    let mut pcm = [0.0; 4];
    let mut output = pcm;
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
    let epoch = sink.select(0).unwrap();
    assert_eq!(
        sink.render(
            Some(Input {
                epoch,
                start_frame: 0,
                samples: &pcm
            }),
            &mut output
        )
        .unwrap(),
        900..902
    );
    assert_eq!(output, [0.75, -0.5, 0.0, 0.0]);
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    assert_eq!(sink.render(None, &mut output).unwrap(), 902..904);
    assert_eq!(output, [0.0; 4]);
    assert!(sink.presented_through().is_none());
}

// Linux delivers multicast to the loopback membership for an IPv4 socket
// bound to 127.0.0.1. TTL 0 also prevents transmission on any physical link.
#[cfg(target_os = "linux")]
#[test]
fn sends_ipv4_multicast_at_ttl_zero_and_rejoins_after_a_stall() {
    use cassist_engine::rtp::{Group, Interface, Receive};
    use std::{
        net::{Ipv4Addr, UdpSocket},
        thread,
        time::{Duration, Instant},
    };

    let destination = Ipv4Addr::new(239, 255, 255, 99);
    let reservation = UdpSocket::bind((destination, 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let group = Group::new(
        (destination, port).into(),
        Interface::V4(Ipv4Addr::LOCALHOST),
    )
    .unwrap();
    assert!(group
        .sender((Ipv4Addr::LOCALHOST, 0).into(), 2, true)
        .is_err());
    let udp = group
        .sender((Ipv4Addr::LOCALHOST, 0).into(), 0, true)
        .unwrap();
    let peer = udp.local_addr().unwrap();
    let mut ingress = group.join(peer).unwrap();
    let mut receiver = Receiver::new(format(), 3, Some(7)).unwrap();
    let mut packetizer = Packetizer::new(
        format(),
        0,
        RtpStart {
            ssrc: 7,
            sequence: 0,
            timestamp: 0,
        },
    );
    let mut pcm = [0.0; 2];
    assert_eq!(ingress.receive(&mut receiver).unwrap(), Receive::Idle);
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    let poll = |ingress: &mut cassist_engine::rtp::MulticastReceiver, receiver: &mut Receiver| {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let result = ingress.receive(receiver).unwrap();
            if result != Receive::Idle {
                return result;
            }
            assert!(Instant::now() < deadline, "multicast loopback timed out");
            thread::yield_now();
        }
    };
    packetizer
        .push(0..1, &[0.25, -0.75], |packet| udp.send(packet).unwrap())
        .unwrap();
    assert_eq!(poll(&mut ingress, &mut receiver), Receive::Accepted);
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
    assert_eq!(pcm, [0.25, -0.75]);
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    packetizer
        .push(1..2, &[-0.5, 0.5], |packet| udp.send(packet).unwrap())
        .unwrap();
    let mut ingress = ingress.rejoin(&mut receiver).unwrap();
    assert_eq!(ingress.receive(&mut receiver).unwrap(), Receive::Idle);
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Silence);
    packetizer
        .push(2..3, &[0.75, -0.125], |packet| udp.send(packet).unwrap())
        .unwrap();
    assert_eq!(poll(&mut ingress, &mut receiver), Receive::Accepted);
    assert_eq!(receiver.pull(&mut pcm).unwrap(), Playout::Audio);
    assert_eq!(pcm, [0.75, -0.125]);

    // Send valid RTP to unicast from the exact configured peer. Also exercise
    // the multicast truncation guard from that peer using an oversized packet.
    drop(ingress);
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .unwrap();
    socket.set_multicast_if_v4(&Ipv4Addr::LOCALHOST).unwrap();
    socket.set_multicast_loop_v4(true).unwrap();
    socket.set_multicast_ttl_v4(0).unwrap();
    socket
        .bind(&std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into())
        .unwrap();
    let udp: UdpSocket = socket.into();
    let mut ingress = group.join(udp.local_addr().unwrap()).unwrap();
    receiver.rejoin();
    packetizer
        .push(3..4, &[0.5, 0.25], |packet| {
            udp.send_to(packet, (Ipv4Addr::LOCALHOST, port)).unwrap();
        })
        .unwrap();
    assert_eq!(ingress.receive(&mut receiver).unwrap(), Receive::Idle);
    udp.send_to(&[0; MAX_DATAGRAM + 5], (destination, port))
        .unwrap();
    assert_eq!(
        poll(&mut ingress, &mut receiver),
        Receive::Dropped(cassist_engine::rtp::Error::Datagram)
    );
}

#[test]
fn rejects_global_or_unscoped_multicast_destinations() {
    use cassist_engine::rtp::{Group, Interface};
    use std::net::Ipv4Addr;
    let v4 = Interface::V4(Ipv4Addr::LOCALHOST);
    assert!(Group::new("224.0.1.1:5004".parse().unwrap(), v4).is_err());
    assert!(Group::new(
        "239.0.0.1:5004".parse().unwrap(),
        Interface::V4(Ipv4Addr::UNSPECIFIED)
    )
    .is_err());
    assert!(Group::new("[ff0e::1%3]:5004".parse().unwrap(), Interface::V6(3)).is_err());
    assert!(Group::new("[ff05::1%3]:5004".parse().unwrap(), Interface::V6(3)).is_err());
    assert!(Group::new("[ff02::1%2]:5004".parse().unwrap(), Interface::V6(3)).is_err());
    assert!(Group::new("[ff02::abcd%3]:5004".parse().unwrap(), Interface::V6(3)).is_ok());
}

#[test]
#[ignore = "manual release-profile cost probe, not a timing assertion"]
fn measure_packetization_and_playout() {
    use std::{hint::black_box, time::Instant};
    let format = L16::new(96, 48_000, 2, 240).unwrap();
    let start = RtpStart {
        ssrc: 1,
        sequence: 0,
        timestamp: 0,
    };
    let mut sender = Packetizer::new(format, 0, start);
    let mut receiver = Receiver::new(format, 16, Some(1)).unwrap();
    let mut pcm = [0.0; 480];
    let dry = [0.23; 480];
    let batches = 100_000;
    for transport in [false, true, false, true, false, true] {
        let t = Instant::now();
        for i in 0..batches {
            let input = black_box(&dry);
            if transport {
                let first = i * 240;
                sender
                    .push(first..first + 240, input, |wire| {
                        receiver.insert(black_box(wire)).unwrap()
                    })
                    .unwrap();
                black_box(receiver.pull(&mut pcm).unwrap());
            } else {
                pcm.copy_from_slice(input);
            }
            black_box(&pcm);
        }
        println!(
            "{transport}: {:.1} ns/block",
            t.elapsed().as_nanos() as f64 / batches as f64
        );
        sender = Packetizer::new(format, 0, start);
        receiver.rejoin();
    }
}
