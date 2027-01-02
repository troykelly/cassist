use cassist_engine::{
    aes67_sdp::{Origin, Transmit},
    broadcast_clock::{
        self as bc,
        ptp::{Admission, Capture, Servo, Source},
        BroadcastClock,
    },
    fanout::{Profile, Read, Scope},
    processing::{Domain, Permission},
    rtp::{
        session::{Binding, Error, SessionRtp},
        Aes67Pcm, Encoding, Group, Interface, PackedError, PackedPoll, Playout, Receive, Receiver,
    },
    session::{
        output::{Error as OutputError, OutputLimits, SessionOutput},
        End, Limits, State,
    },
    Config, ContentEpoch, Input, Tracking,
};
use std::{
    hint::black_box,
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    num::{NonZeroU32, NonZeroUsize},
    time::{Duration, Instant},
};

const NOW: u64 = 100_000_000;
const START: u64 = 4800;
const SCOPE: Scope = Scope {
    domain: Domain(1),
    permission: Permission(2),
};
fn n(x: usize) -> NonZeroUsize {
    x.try_into().unwrap()
}
fn u(x: u32) -> NonZeroU32 {
    x.try_into().unwrap()
}
fn profile() -> Profile {
    Profile::l16(&[0, 1]).unwrap()
}
fn pcm() -> Aes67Pcm {
    Aes67Pcm::new(Encoding::L16, 98, 48000, 2, 48).unwrap()
}
fn setup(count: usize, port: u16) -> (SessionOutput, ContentEpoch, BroadcastClock, Transmit) {
    let (output, content, clock, tx, _) = admitted(count, port);
    (output, content, clock, tx)
}
fn admitted(
    count: usize,
    port: u16,
) -> (
    SessionOutput,
    ContentEpoch,
    BroadcastClock,
    Transmit,
    Admission,
) {
    let mut output = SessionOutput::new(
        Limits {
            programme: Config {
                sample_rate: u(48000),
                channels: n(2),
                max_block_frames: n(480),
                history_blocks: n(8),
                max_receivers: n(count),
            },
            max_fade_frames: u(48),
            recovery_frames: u(2),
            max_announcements: n(2),
            max_clip_frames: n(8),
            attack_frames: u(1),
            release_frames: u(2),
        },
        OutputLimits {
            scope: SCOPE,
            history_blocks: n(2),
        },
        START,
        &vec![profile(); count],
    )
    .unwrap();
    let content = output.select(output.id(), 0).unwrap();
    let mut clock = BroadcastClock::new(bc::Config {
        sample_rate: u(48000),
        max_age_ns: 1_000_000_000.try_into().unwrap(),
        min_spacing_ns: NOW.try_into().unwrap(),
        horizon_frames: u(10_000_000),
        max_error_ns: 1_000_000.try_into().unwrap(),
        max_rate_error_ppb: 1000,
    })
    .unwrap();
    let domain = bc::Domain {
        profile: bc::Profile::Aes67Ptp,
        number: 12,
        grandmaster: [2, 0, 0, 255, 254, 0, 0, 1],
        time_base: 7,
    };
    let source = Source {
        ifindex: u(2),
        phc_index: 0,
        generation: 1.try_into().unwrap(),
        domain,
    };
    let admission = Admission::arm(&mut clock, source, 0).unwrap();
    let epoch = admission.epoch();
    for i in 0..2 {
        let now = i * NOW;
        admission
            .submit(
                &mut clock,
                now,
                Capture {
                    epoch,
                    source,
                    before_ns: now,
                    after_ns: now,
                    frame: i * START,
                    phc_tai_ns: 89_478_385_000_000 + now,
                    offset_ns: 0,
                    clock_error_ns: 100.try_into().unwrap(),
                    latch_error_ns: 50.try_into().unwrap(),
                    servo: Servo::LockedFollower,
                    time_traceable: true,
                    frequency_traceable: true,
                    ptp_timescale: true,
                    hardware_timestamping: true,
                },
            )
            .unwrap();
    }
    let route = Transmit::new(
        Origin {
            address: Ipv4Addr::new(192, 0, 2, 1),
            session: 1,
            revision: 1,
        },
        SocketAddrV4::new(Ipv4Addr::new(239, 255, 41, 17), port),
        pcm(),
        0,
        &mut clock,
        epoch,
        NOW,
    )
    .unwrap();
    (output, content, clock, route, admission)
}
#[test]
fn follower_loss_fences_a_buffered_prefix_before_emit() {
    let (mut out, c, mut clock, tx, admission) = admitted(1, 5004);
    let mut sink = bind(&mut out, 0, &mut clock, tx);
    render(&mut out, c, 20);
    sink.poll(&mut out, &mut clock, || NOW, |_| panic!())
        .unwrap();
    render(&mut out, c, 28);
    admission.lost(&mut clock, NOW).unwrap();
    let Err(Error::Clock { discarded, .. }) = sink.poll(&mut out, &mut clock, || NOW, |_| panic!())
    else {
        panic!()
    };
    assert_eq!(discarded, START..START + 48);
    assert_eq!(out.subscribers(), 0);
    assert_eq!(out.checkpoint(), None);
}
fn binding(out: &SessionOutput, slot: usize, route: Transmit) -> Binding {
    Binding {
        endpoint: out.endpoint(slot).unwrap(),
        scope: SCOPE,
        profile: profile(),
        route,
        ssrc: 7 + slot as u32,
        sequence: u16::MAX,
    }
}
fn bind(
    out: &mut SessionOutput,
    slot: usize,
    clock: &mut BroadcastClock,
    route: Transmit,
) -> SessionRtp {
    SessionRtp::bind(out, out.id(), binding(out, slot, route), clock, NOW).unwrap()
}
fn render(out: &mut SessionOutput, content: ContentEpoch, frames: usize) {
    render_samples(out, content, frames, 0.5);
}

fn render_samples(out: &mut SessionOutput, content: ContentEpoch, frames: usize, sample: f32) {
    let head = out.head();
    let block = out
        .render(
            out.id(),
            head,
            Some(Input {
                epoch: content,
                start_frame: head - START,
                samples: &[sample; 960][..frames * 2],
            }),
            [None, None],
            &mut [0.; 960][..frames * 2],
        )
        .unwrap();
    let encodes = usize::from(block.published.dropped_subscribers == 0);
    assert_eq!(block.published.encodes, encodes);
    assert_eq!(block.published.encoded_bytes, frames * 4 * encodes);
}
#[test]
fn unique_claim_aligned_payload_aliases_ring_and_wraps() {
    let (mut out, c, mut clock, tx) = setup(2, 5004);
    let owner = out.id();
    let ep = out.endpoint(0).unwrap();
    for invalid in 0..2 {
        let mut b = binding(&out, 0, tx);
        if invalid == 0 {
            b.scope.permission = Permission(9)
        } else {
            b.profile = Profile::l16(&[1, 0]).unwrap()
        };
        assert!(SessionRtp::bind(&mut out, owner, b, &mut clock, NOW).is_err());
    }
    let mut sink = bind(&mut out, 0, &mut clock, tx);
    let b = binding(&out, 0, tx);
    assert!(SessionRtp::bind(&mut out, owner, b, &mut clock, NOW).is_err());
    assert!(out.next(owner, ep).is_err());
    assert_eq!(out.subscribers(), 2);
    render(&mut out, c, 96);
    let b = binding(&out, 1, tx);
    assert!(SessionRtp::bind(&mut out, owner, b, &mut clock, NOW).is_err());
    let Read::Block(block) = out.next(owner, out.endpoint(1).unwrap()).unwrap() else {
        panic!()
    };
    let address = block.bytes.as_ptr();
    let mut i = 0;
    assert_eq!(
        sink.poll(
            &mut out,
            &mut clock,
            || NOW,
            |pkt| {
                assert_eq!(pkt.payload().as_ptr(), address.wrapping_add(i * 192));
                assert_eq!(pkt.payload(), [64, 0].repeat(96));
                assert_eq!(&pkt.header()[..2], &[0x80, 98]);
                assert_eq!(
                    &pkt.header()[2..4],
                    &u16::MAX.wrapping_add(i as u16).to_be_bytes()
                );
                assert_eq!(
                    &pkt.header()[4..8],
                    &(u32::MAX - 15).wrapping_add(i as u32 * 48).to_be_bytes()
                );
                i += 1;
                Ok(())
            }
        )
        .unwrap(),
        PackedPoll::Block { packets: 2 }
    );
    assert_eq!(out.checkpoint(), None);
    out.reset_receivers(owner).unwrap();
    let mut replacement = bind(&mut out, 0, &mut clock, tx);
    assert!(sink
        .poll(&mut out, &mut clock, || NOW, |_| panic!())
        .is_err());
    assert_eq!(out.tracking(), Tracking::Active);
    render(&mut out, c, 48);
    replacement
        .poll(&mut out, &mut clock, || NOW, |_| Ok(()))
        .unwrap();
    out.stop(owner).unwrap();
    assert!(replacement
        .poll(&mut out, &mut clock, || NOW, |_| panic!())
        .is_err());
    assert_eq!(out.subscribers(), 0);
}
#[test]
fn rejoin_keeps_survivor_partial_packet_and_unread_audio_without_credit() {
    let (mut out, content, mut clock, route) = setup(2, 5004);
    let owner = out.id();
    let mut survivor = bind(&mut out, 0, &mut clock, route);
    let survivor_endpoint = survivor.endpoint();
    let mut old = bind(&mut out, 1, &mut clock, route);
    let failed = old.endpoint();

    render(&mut out, content, 31);
    assert_eq!(
        survivor
            .poll(&mut out, &mut clock, || NOW, |_| panic!())
            .unwrap(),
        PackedPoll::Block { packets: 0 }
    );
    render_samples(&mut out, content, 17, -0.5);
    old.abandon(&mut out).unwrap();
    assert_eq!(out.subscribers(), 1);

    let replacement = |scope| Binding {
        endpoint: failed,
        scope,
        profile: profile(),
        route,
        ssrc: 99,
        sequence: 42,
    };
    assert!(matches!(
        SessionRtp::rebind_failed(
            &mut out,
            owner,
            replacement(Scope {
                permission: Permission(9),
                ..SCOPE
            }),
            &mut clock,
            NOW,
        ),
        Err(Error::Output(OutputError::Config))
    ));
    assert_eq!(out.subscribers(), 1);
    assert_eq!(out.endpoint(1), None);
    let mut recovered =
        SessionRtp::rebind_failed(&mut out, owner, replacement(SCOPE), &mut clock, NOW).unwrap();
    assert_eq!(out.head(), START + 48);
    assert_eq!(out.endpoint(0), Some(survivor_endpoint));
    assert_eq!(out.subscribers(), 2);
    assert_ne!(recovered.endpoint(), failed);
    assert!(matches!(
        SessionRtp::rebind_failed(&mut out, owner, replacement(SCOPE), &mut clock, NOW),
        Err(Error::Output(OutputError::StaleEndpoint))
    ));
    assert_eq!(
        out.delivery_failed(owner, failed),
        Err(OutputError::StaleEndpoint)
    );
    assert_eq!(
        out.presented(owner, failed, START..START + 48),
        Err(OutputError::StaleEndpoint)
    );

    let mut poll = |rtp: &mut SessionRtp,
                    out: &mut SessionOutput,
                    seq: u16,
                    timestamp: u32,
                    ssrc: u32,
                    expected: &[[u8; 2]; 48]| {
        let mut emitted = 0;
        let result = rtp
            .poll(
                out,
                &mut clock,
                || NOW,
                |packet| {
                    assert_eq!(&packet.header()[2..4], &seq.to_be_bytes());
                    assert_eq!(&packet.header()[4..8], &timestamp.to_be_bytes());
                    assert_eq!(&packet.header()[8..12], &ssrc.to_be_bytes());
                    assert_eq!(packet.payload().len(), 192);
                    let (frames, remainder) = packet.payload().as_chunks::<4>();
                    assert!(remainder.is_empty());
                    for (frame, sample) in frames.iter().zip(expected) {
                        assert_eq!(*frame, [sample[0], sample[1], sample[0], sample[1]]);
                    }
                    emitted += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(result, PackedPoll::Block { packets: 1 });
        assert_eq!(emitted, 1);
    };
    let mut mixed = [[64, 0]; 48];
    mixed[31..].fill([192, 0]);
    poll(&mut survivor, &mut out, u16::MAX, u32::MAX - 15, 7, &mixed);
    render(&mut out, content, 48);
    poll(&mut survivor, &mut out, 0, 32, 7, &[[64, 0]; 48]);
    poll(&mut recovered, &mut out, 42, 32, 99, &[[64, 0]; 48]);

    assert_eq!(out.tracking(), Tracking::Suspended);
    assert_eq!(out.checkpoint(), None);
    assert_eq!(
        out.presented(owner, survivor_endpoint, START..START + 96),
        Err(OutputError::NoCohort)
    );
    assert_eq!(
        out.presented(owner, recovered.endpoint(), START + 48..START + 96),
        Err(OutputError::NoCohort)
    );
    out.reset_receivers(owner).unwrap();
    assert_eq!(out.tracking(), Tracking::Active);
    assert_eq!(
        out.delivery_failed(owner, survivor_endpoint),
        Err(OutputError::StaleEndpoint)
    );
    assert_eq!(
        out.delivery_failed(owner, recovered.endpoint()),
        Err(OutputError::StaleEndpoint)
    );
}

#[test]
fn partial_delivery_loss_or_clock_expiry_retires_only_current_reader() {
    for expire in [false, true] {
        let (mut out, c, mut clock, tx) = setup(2, 5004);
        let mut sink = bind(&mut out, 0, &mut clock, tx);
        render(&mut out, c, 31);
        assert_eq!(
            sink.poll(&mut out, &mut clock, || NOW, |_| panic!())
                .unwrap(),
            PackedPoll::Block { packets: 0 }
        );
        render(&mut out, c, 81);
        let now = std::cell::Cell::new(NOW);
        let mut calls = 0;
        let err = sink
            .poll(
                &mut out,
                &mut clock,
                || now.get(),
                |pkt| {
                    assert_eq!(pkt.payload().len(), 192);
                    calls += 1;
                    if expire {
                        now.set(NOW + 2_000_000_000);
                    }
                    if calls == 2 {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    Ok(())
                },
            )
            .unwrap_err();
        match err {
            Error::Clock { discarded, .. } if expire => {
                assert_eq!(discarded, START + 48..START + 112)
            }
            Error::Packet(PackedError::Delivery { undelivered, .. }) if !expire => {
                assert_eq!(undelivered, START + 48..START + 112)
            }
            e => panic!("{e:?}"),
        }
        assert_eq!(calls, if expire { 1 } else { 2 });
        assert_eq!(out.subscribers(), 1);
        assert_eq!(out.tracking(), Tracking::Suspended);
        assert_eq!(
            sink.poll(&mut out, &mut clock, || NOW, |_| panic!())
                .unwrap(),
            PackedPoll::Closed
        );
        assert_eq!(out.checkpoint(), None);
    }
}
#[test]
fn rebind_after_partial_emit_failure_preserves_the_healthy_stream() {
    let (mut out, content, mut clock, route) = setup(2, 5004);
    let owner = out.id();
    let mut survivor = bind(&mut out, 0, &mut clock, route);
    let healthy = survivor.endpoint();
    let mut old = bind(&mut out, 1, &mut clock, route);
    let failed = old.endpoint();

    let check =
        |header: &[u8], payload: &[u8], seq: u16, ts: u32, ssrc: u32, samples: &[u8; 48]| {
            assert_eq!(&header[2..4], &seq.to_be_bytes());
            assert_eq!(&header[4..8], &ts.to_be_bytes());
            assert_eq!(&header[8..12], &ssrc.to_be_bytes());
            assert_eq!(payload.len(), 192);
            let (frames, remainder) = payload.as_chunks::<4>();
            assert!(remainder.is_empty());
            for (frame, &sample) in frames.iter().zip(samples) {
                assert_eq!(*frame, [sample, 0, sample, 0]);
            }
        };
    let mut mixed = [64; 48];
    mixed[31..].fill(192);
    let negative = [192; 48];
    let queued = [(u16::MAX, u32::MAX - 15, mixed), (0, 32, negative)];

    render(&mut out, content, 31);
    for adapter in [&mut survivor, &mut old] {
        assert_eq!(
            adapter
                .poll(
                    &mut out,
                    &mut clock,
                    || NOW,
                    |_| panic!("short prefix emitted")
                )
                .unwrap(),
            PackedPoll::Block { packets: 0 }
        );
    }
    render_samples(&mut out, content, 81, -0.5);
    let mut calls = 0;
    let error = old
        .poll(
            &mut out,
            &mut clock,
            || NOW,
            |packet| {
                let (seq, ts, samples) = &queued[calls];
                check(packet.header(), packet.payload(), *seq, *ts, 8, samples);
                calls += 1;
                if calls == 2 {
                    Err(io::ErrorKind::WouldBlock.into())
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
    assert!(
        matches!(error, Error::Packet(PackedError::Delivery { undelivered, .. }) if undelivered == (START + 48..START + 112))
    );
    assert_eq!(calls, 2);
    assert_eq!(out.tracking(), Tracking::Suspended);
    assert_eq!(out.subscribers(), 1);
    assert_eq!(out.endpoint(1), None);
    assert_eq!(
        old.poll(
            &mut out,
            &mut clock,
            || NOW,
            |_| panic!("retired adapter emitted")
        )
        .unwrap(),
        PackedPoll::Closed
    );
    let replacement = || Binding {
        endpoint: failed,
        scope: SCOPE,
        profile: profile(),
        route,
        ssrc: 99,
        sequence: 42,
    };
    let mut recovered =
        SessionRtp::rebind_failed(&mut out, owner, replacement(), &mut clock, NOW).unwrap();
    assert_eq!(out.tracking(), Tracking::Suspended);
    assert_eq!(out.head(), START + 112);
    assert_eq!(out.subscribers(), 2);
    assert_eq!(out.endpoint(0), Some(healthy));
    assert_eq!(out.endpoint(1), Some(recovered.endpoint()));
    assert_ne!(recovered.endpoint(), failed);
    assert_eq!(
        recovered
            .poll(
                &mut out,
                &mut clock,
                || NOW,
                |_| panic!("replacement replayed audio")
            )
            .unwrap(),
        PackedPoll::Empty
    );
    assert!(matches!(
        SessionRtp::rebind_failed(&mut out, owner, replacement(), &mut clock, NOW),
        Err(Error::Output(OutputError::StaleEndpoint))
    ));
    assert_eq!(
        out.delivery_failed(owner, failed),
        Err(OutputError::StaleEndpoint)
    );
    assert_eq!(
        out.presented(owner, failed, START..START + 48),
        Err(OutputError::StaleEndpoint)
    );

    let mut poll = |adapter: &mut SessionRtp,
                    out: &mut SessionOutput,
                    ssrc,
                    expected: &[(u16, u32, [u8; 48])]| {
        let mut emitted = 0;
        let result = adapter
            .poll(
                out,
                &mut clock,
                || NOW,
                |packet| {
                    let (seq, ts, samples) = &expected[emitted];
                    check(packet.header(), packet.payload(), *seq, *ts, ssrc, samples);
                    emitted += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(emitted, expected.len());
        assert_eq!(result, PackedPoll::Block { packets: emitted });
    };
    poll(&mut survivor, &mut out, 7, &queued);
    render_samples(&mut out, content, 48, 0.25);
    let mut across_rebind = [32; 48];
    across_rebind[..16].fill(192);
    poll(&mut survivor, &mut out, 7, &[(1, 80, across_rebind)]);
    poll(&mut recovered, &mut out, 99, &[(42, 96, [32; 48])]);
    render(&mut out, content, 32);
    let mut suffix = [64; 48];
    suffix[..16].fill(32);
    poll(&mut survivor, &mut out, 7, &[(2, 128, suffix)]);

    assert_eq!(out.tracking(), Tracking::Suspended);
    assert_eq!(out.checkpoint(), None);
    assert_eq!(
        out.presented(owner, healthy, START..START + 192),
        Err(OutputError::NoCohort)
    );
    assert_eq!(
        out.presented(owner, recovered.endpoint(), START + 112..START + 160),
        Err(OutputError::NoCohort)
    );
}

#[test]
fn reset_clock_overrun_and_short_timer_drain_never_pad_or_replay() {
    for case in 0..3 {
        let (mut out, c, mut clock, tx) = setup(1, 5004);
        let mut sink = bind(&mut out, 0, &mut clock, tx);
        if case == 0 {
            out.schedule(out.id(), START + 17, u(2), None).unwrap();
        }
        render(&mut out, c, 17);
        sink.poll(&mut out, &mut clock, || NOW, |_| panic!())
            .unwrap();
        if case == 1 {
            for _ in 0..3 {
                render(&mut out, c, 10);
            }
        }
        if case == 2 {
            clock = setup(1, 5004).2;
        }
        let result = sink.poll(&mut out, &mut clock, || NOW, |_| panic!());
        match result {
            Ok(PackedPoll::Drained { discarded: Some(r) }) if case == 0 => {
                assert_eq!(r, START..START + 17)
            }
            Ok(PackedPoll::Resync {
                discarded: Some(r), ..
            }) if case == 1 => assert_eq!(r, START..START + 17),
            Err(Error::Clock { discarded, .. }) if case == 2 => {
                assert_eq!(discarded, START..START + 17)
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(out.subscribers(), 0);
        assert_eq!(out.checkpoint(), None);
    }
}
#[test]
fn clean_rtp_drain_after_rejoin_does_not_confirm_an_armed_timer() {
    let (mut out, content, mut clock, route) = setup(2, 5004);
    let owner = out.id();
    let mut survivor = bind(&mut out, 0, &mut clock, route);
    let mut old = bind(&mut out, 1, &mut clock, route);
    let mut replacement = binding(&out, 1, route);
    replacement.ssrc = 99;
    replacement.sequence = 42;

    // One whole packet before rejoin, then one whole packet through the deadline.
    out.schedule(owner, START + 96, u(2), None).unwrap();
    render(&mut out, content, 48);
    old.abandon(&mut out).unwrap();
    assert_eq!(out.state(), State::Live);
    let mut recovered =
        SessionRtp::rebind_failed(&mut out, owner, replacement, &mut clock, NOW).unwrap();
    assert_eq!(out.head(), START + 48);
    render(&mut out, content, 48);
    assert_eq!(out.head(), START + 96);
    assert_eq!(out.state(), State::Ended(End::TimerUnconfirmed));

    for (sink, sequences) in [
        (&mut survivor, &[u16::MAX, 0][..]),
        (&mut recovered, &[42][..]),
    ] {
        for sequence in sequences {
            let mut sent = 0;
            assert_eq!(
                sink.poll(
                    &mut out,
                    &mut clock,
                    || NOW,
                    |packet| {
                        assert_eq!(&packet.header()[2..4], &sequence.to_be_bytes());
                        assert_eq!(packet.payload().len(), 192);
                        sent += 1;
                        Ok(())
                    }
                )
                .unwrap(),
                PackedPoll::Block { packets: 1 }
            );
            assert_eq!(sent, 1);
        }
        assert_eq!(
            sink.poll(&mut out, &mut clock, || NOW, |_| panic!("extra packet"))
                .unwrap(),
            PackedPoll::Drained { discarded: None }
        );
    }
    assert_eq!(out.subscribers(), 0);
    assert_eq!(out.checkpoint(), None);
    assert_eq!(out.state(), State::Ended(End::TimerUnconfirmed));
}

#[test]
fn foreign_owner_cannot_consume_or_cancel_and_full_drain_is_not_presentation() {
    let (mut out, content, mut clock, tx) = setup(1, 5004);
    let mut foreign = setup(1, 5004).0;
    let mut sink = bind(&mut out, 0, &mut clock, tx);
    assert!(sink.abandon(&mut foreign).is_err());
    assert!(sink
        .poll(&mut foreign, &mut clock, || NOW, |_| panic!())
        .is_err());
    assert_eq!(foreign.subscribers(), 1);
    out.schedule(out.id(), START + 48, u(2), None).unwrap();
    render(&mut out, content, 48);
    assert_eq!(
        sink.poll(&mut out, &mut clock, || NOW, |_| Ok(())).unwrap(),
        PackedPoll::Block { packets: 1 }
    );
    assert_eq!(
        sink.poll(&mut out, &mut clock, || NOW, |_| panic!())
            .unwrap(),
        PackedPoll::Drained { discarded: None }
    );
    assert_eq!(out.checkpoint(), None);
    assert_eq!(out.subscribers(), 0);
}

fn loopback(packets: usize) {
    let port = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (mut out, c, mut clock, tx) = setup(1, port);
    let group = Group::new(
        tx.description().destination().into(),
        Interface::V4(Ipv4Addr::LOCALHOST),
    )
    .unwrap();
    let sender = group
        .sender((Ipv4Addr::LOCALHOST, 0).into(), 0, true)
        .unwrap();
    let mut socket = group.join(sender.local_addr().unwrap()).unwrap();
    let mut receive = Receiver::new(pcm(), 8, Some(7)).unwrap();
    let mut sink = bind(&mut out, 0, &mut clock, tx);
    let mut bytes = 0;
    let start = Instant::now();
    for _ in 0..packets {
        render(&mut out, c, 48);
        sink.poll(
            &mut out,
            &mut clock,
            || NOW,
            |p| {
                let length = p.header().len() + p.payload().len();
                sender.send_packed(p)?;
                bytes += length;
                Ok(())
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match socket.receive(&mut receive).unwrap() {
                Receive::Accepted => break,
                Receive::Idle if Instant::now() < deadline => std::thread::yield_now(),
                r => panic!("{r:?}"),
            }
        }
        let mut samples = [0.; 96];
        assert_eq!(receive.pull(&mut samples).unwrap(), Playout::Audio);
        assert_eq!(samples, [0.5; 96]);
    }
    println!(
        "loopback packets={packets} RTP bytes={bytes} elapsed_us={}",
        start.elapsed().as_micros()
    );
    assert_eq!(bytes, 204 * packets);
    assert_eq!(out.checkpoint(), None);
    sink.abandon(&mut out).unwrap();
    assert_eq!(out.subscribers(), 0);
}
#[test]
fn host_only_vectored_multicast() {
    loopback(8);
}

#[test]
#[ignore = "manual ARM cost probe"]
fn measure_session_rtp() {
    const BLOCKS: usize = 4000;
    for count in [1, 2, 16] {
        let mut samples = [[0u128; 5]; 2];
        for trial in [0, 1, 2, 3, 4] {
            for mode in [trial % 2, 1 - trial % 2] {
                let (mut out, c, mut clock, tx) = setup(count, 5004);
                let endpoints: Vec<_> = (0..count).map(|i| out.endpoint(i).unwrap()).collect();
                let mut sinks: Vec<_> = if mode == 1 {
                    (0..count)
                        .map(|i| bind(&mut out, i, &mut clock, tx))
                        .collect()
                } else {
                    vec![]
                };
                let mut total = 0;
                let start = Instant::now();
                for _ in 0..BLOCKS {
                    render(&mut out, c, 480);
                    if mode == 0 {
                        for &ep in &endpoints {
                            let Read::Block(p) = out.next(out.id(), ep).unwrap() else {
                                panic!()
                            };
                            total += black_box(p.bytes).len();
                        }
                    } else {
                        for sink in &mut sinks {
                            sink.poll(
                                &mut out,
                                &mut clock,
                                || NOW,
                                |p| {
                                    total += black_box(p.payload()).len();
                                    black_box(p.header());
                                    Ok(())
                                },
                            )
                            .unwrap();
                        }
                    }
                }
                samples[mode][trial] = start.elapsed().as_nanos() / BLOCKS as u128;
                assert_eq!(total, 1920 * count * BLOCKS);
            }
        }
        for row in &mut samples {
            row.sort();
        }
        println!(
            "sinks={count} raw_ns={} qualified_ns={} adapter_bytes={}",
            samples[0][2],
            samples[1][2],
            size_of::<SessionRtp>()
        );
    }
}

#[test]
#[ignore = "manual host-only UDP cost probe"]
fn measure_session_loopback() {
    loopback(100_000);
}
