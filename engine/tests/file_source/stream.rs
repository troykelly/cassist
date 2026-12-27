use super::{session_output_at, wave, Fixture};
use cassist_engine::{
    aes67_sdp::{Origin, Transmit},
    broadcast_clock::{
        self as bc,
        ptp::{
            window::{packet_window, Budget, Error as Timing},
            Admission, Capture, Servo, Source,
        },
        BroadcastClock,
    },
    fanout::{Profile, Scope},
    graph::{processing_graph, Change, NodeId, NodeKind, ProcessingControl, ProcessingRender},
    processing::{Anchor, Domain, Format, Operation, Permission, Spec},
    rtp::{Aes67Pcm, Encoding, Packet},
    session::reservation::{
        FirstBlockError, Graph, HandoffFence, Owner, StreamError, StreamPoll, StreamStart,
    },
};
use std::{io, net::UdpSocket, sync::atomic::AtomicBool};

const START: u64 = 5280;
const PERIOD: u64 = 1_000_000;
const NOW: u64 = 100_000_100;
const BUDGET: Budget = Budget {
    min_lead_ns: 1_000_000,
    max_lead_ns: 3_000_000,
    wire_delay_ns: 50_000,
    monotonic_delay_ns: 51_000,
    read_error_ns: 11,
};
const SCOPE: Scope = Scope {
    domain: Domain(4),
    permission: Permission(3),
};
const SOURCE: NodeId = NodeId(1);
const TAP: NodeId = NodeId(2);

fn fixture() -> (
    BroadcastClock,
    Admission,
    Owner,
    ProcessingControl,
    ProcessingRender,
) {
    let source = Source {
        ifindex: 10.try_into().unwrap(),
        phc_index: 0,
        generation: 1.try_into().unwrap(),
        domain: bc::Domain {
            profile: bc::Profile::Aes67Ptp,
            number: 12,
            grandmaster: [1; 8],
            time_base: 7,
        },
    };
    let mut clock = BroadcastClock::new(bc::Config {
        sample_rate: 48000.try_into().unwrap(),
        min_spacing_ns: 100_000_000.try_into().unwrap(),
        max_age_ns: 200_000_000.try_into().unwrap(),
        horizon_frames: 4800.try_into().unwrap(),
        max_rate_error_ppb: 1000,
        max_error_ns: 5000.try_into().unwrap(),
    })
    .unwrap();
    let ptp = Admission::arm(&mut clock, source, 0).unwrap();
    for i in 0..2 {
        let t = i * 100_000_000;
        ptp.submit(
            &mut clock,
            t + 100,
            Capture {
                epoch: ptp.epoch(),
                source,
                servo: Servo::LockedFollower,
                ptp_timescale: true,
                time_traceable: true,
                frequency_traceable: true,
                hardware_timestamping: true,
                before_ns: t,
                after_ns: t + 100,
                frame: i * 4800,
                phc_tai_ns: 1_000_000_000 + t,
                offset_ns: -50,
                clock_error_ns: 100.try_into().unwrap(),
                latch_error_ns: 50.try_into().unwrap(),
            },
        )
        .unwrap();
    }
    let tx = Transmit::new(
        Origin {
            session: 1,
            revision: 1,
            address: "192.0.2.1".parse().unwrap(),
        },
        "239.1.2.3:5004".parse().unwrap(),
        Aes67Pcm::new(Encoding::L16, 98, 48000, 2, 48).unwrap(),
        17,
        &mut clock,
        ptp.epoch(),
        NOW,
    )
    .unwrap();
    let owner = Owner::new(tx, SCOPE, Profile::l16(&[0, 1]).unwrap()).unwrap();
    let (mut control, mut render) = processing_graph(SCOPE.domain, 48).unwrap();
    control
        .submit(
            0,
            &[
                Change::Add(SOURCE, NodeKind::Source),
                Change::Add(TAP, NodeKind::Output),
                Change::Connect(SOURCE, TAP),
            ],
            &[
                Spec {
                    node: SOURCE,
                    permission: SCOPE.permission,
                    operation: Operation::Source {
                        format: Format {
                            rate: 48000.try_into().unwrap(),
                            channels: 2,
                        },
                        anchor: Anchor {
                            epoch: 8,
                            programme_frame: START,
                            content_frame: 1,
                        },
                    },
                },
                Spec {
                    node: TAP,
                    permission: SCOPE.permission,
                    operation: Operation::Output,
                },
            ],
        )
        .unwrap();
    render.begin_block();
    (clock, ptp, owner, control, render)
}

#[test]
fn continuous_descriptor_udp_is_paced_and_discards_tail() {
    let raw: Vec<i16> = (-147..147).collect(); // 1 seek + 3 packets + 2 tail frames
    let wav = Fixture::new(&wave(2, &raw)).open().unwrap();
    let (mut clock, ptp, owner, control, mut render) = fixture();
    let win = packet_window(&mut clock, ptp.epoch(), NOW, START, BUDGET).unwrap();
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = rx.local_addr().unwrap();
    rx.set_read_timeout(Some(std::time::Duration::from_secs(1)))
        .unwrap();
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.set_nonblocking(true).unwrap();
    let mut output = session_output_at(48, START);
    let cancel = AtomicBool::new(false);
    let fence = HandoffFence::default();
    let mut scratch = [0.; 96];
    let ready = owner
        .reserve(
            &wav,
            &output,
            1,
            Graph {
                control: &control,
                render: &render,
                source: SOURCE,
                tap: TAP,
            },
            &mut clock,
            NOW,
            NOW + 1,
            &cancel,
        )
        .unwrap()
        .preroll(&mut scratch, || NOW)
        .unwrap();
    let mut stream = ready
        .start_stream(
            &mut output,
            &control,
            &mut render,
            (SOURCE, TAP),
            &mut clock,
            NOW,
            StreamStart {
                fence: &fence,
                budget: BUDGET,
                min_gap_ns: 500_000.try_into().unwrap(),
                ssrc: 7,
                sequence: 65534,
            },
            |data| {
                let mut bytes = [0; 204];
                bytes[..12].copy_from_slice(data.header());
                bytes[12..].copy_from_slice(data.payload());
                assert_eq!(tx.send_to(&bytes, addr)?, 204);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        stream.poll(&mut clock, || NOW).unwrap(),
        StreamPoll::WaitUntil(win.earliest_ns())
    );
    for idx in 0..3 {
        if idx != 1 {
            let job = stream.request_decode().unwrap().unwrap();
            assert!(stream.request_decode().unwrap().is_none());
            let completion =
                std::thread::scope(|scope| scope.spawn(|| job.decode()).join().unwrap());
            stream.receive(completion).unwrap();
        }
        let at = win.earliest_ns() + idx * PERIOD;
        if idx > 0 {
            assert_eq!(
                stream.poll(&mut clock, || at - 1).unwrap(),
                StreamPoll::WaitUntil(at)
            );
        }
        assert_eq!(stream.poll(&mut clock, || at).unwrap(), StreamPoll::Sent);
        let mut bytes = [0; 204];
        assert_eq!(rx.recv(&mut bytes).unwrap(), 204);
        let p = Packet::parse(&bytes).unwrap();
        assert_eq!(p.sequence, 65534_u16.wrapping_add(idx as u16));
        assert_eq!(p.timestamp, 48000 + START as u32 + 17 + 48 * idx as u32);
        assert_eq!(p.ssrc, 7);
        let expected = &raw[(2 + idx as usize * 96)..(2 + (idx as usize + 1) * 96)];
        assert!(p
            .payload
            .as_chunks::<2>()
            .0
            .iter()
            .zip(expected)
            .all(|(b, v)| *b == v.to_be_bytes()));
    }
    let tail = stream.request_decode().unwrap().unwrap().decode();
    stream.receive(tail).unwrap();
    assert_eq!(
        stream
            .poll(&mut clock, || win.earliest_ns() + 2 * PERIOD)
            .unwrap(),
        StreamPoll::Finished {
            discarded_tail_frames: 2
        }
    );
    assert!(matches!(
        stream.poll(&mut clock, || NOW),
        Err(StreamError::Closed)
    ));
    drop(stream);
    assert_eq!(output.head(), START + 144);
    assert_eq!(output.subscribers(), 0);
    assert!(output.checkpoint().is_none());
    rx.set_nonblocking(true).unwrap();
    assert_eq!(
        rx.recv(&mut [0; 204]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn terminal_faults_stop_without_replay_and_loan_retains_lease() {
    let wav = Fixture::new(&wave(2, &[17; 2 + 96 * 3])).open().unwrap();
    for mode in [
        "late", "missing", "clock", "revoke", "admitted", "blocked", "drop", "panic",
    ] {
        let (mut clock, ptp, owner, control, mut render) = fixture();
        let win = packet_window(&mut clock, ptp.epoch(), NOW, START, BUDGET).unwrap();
        let mut output = session_output_at(48, START);
        let cancel = AtomicBool::new(false);
        let fence = HandoffFence::default();
        let mut scratch = [0.; 96];
        let mut sends = 0;
        let ready = owner
            .reserve(
                &wav,
                &output,
                1,
                Graph {
                    control: &control,
                    render: &render,
                    source: SOURCE,
                    tap: TAP,
                },
                &mut clock,
                NOW,
                NOW + 1,
                &cancel,
            )
            .unwrap()
            .preroll(&mut scratch, || NOW)
            .unwrap();
        let mut stream = ready
            .start_stream(
                &mut output,
                &control,
                &mut render,
                (SOURCE, TAP),
                &mut clock,
                NOW,
                StreamStart {
                    fence: &fence,
                    budget: BUDGET,
                    min_gap_ns: 500_000.try_into().unwrap(),
                    ssrc: 7,
                    sequence: 0,
                },
                |_| {
                    sends += 1;
                    if mode == "admitted" {
                        assert!(!fence.revoke());
                    }
                    if mode == "panic" {
                        panic!("synthetic sink unwind");
                    }
                    if mode == "blocked" {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    Ok(())
                },
            )
            .unwrap();
        let job = stream.request_decode().unwrap().unwrap();
        match mode {
            "late" => assert!(matches!(
                stream.poll(&mut clock, || win.latest_ns() + 1),
                Err(StreamError::Timing(Timing::Late))
            )),
            "missing" => {
                assert_eq!(
                    stream.poll(&mut clock, || win.earliest_ns()).unwrap(),
                    StreamPoll::Sent
                );
                let win2 = packet_window(
                    &mut clock,
                    ptp.epoch(),
                    win.earliest_ns(),
                    START + 48,
                    BUDGET,
                )
                .unwrap();
                assert!(matches!(
                    stream.poll(&mut clock, || win2.latest_ns()),
                    Err(StreamError::DecodeLate)
                ));
            }
            "clock" => {
                ptp.lost(&mut clock, win.earliest_ns()).unwrap();
                assert!(matches!(
                    stream.poll(&mut clock, || win.earliest_ns()),
                    Err(StreamError::Timing(Timing::Clock(_)))
                ));
            }
            "revoke" => {
                let mut reads = 0;
                assert!(matches!(
                    stream.poll(&mut clock, || {
                        reads += 1;
                        if reads == 4 {
                            assert!(fence.revoke());
                        }
                        win.earliest_ns()
                    }),
                    Err(StreamError::Commit(FirstBlockError::Revoked))
                ));
            }
            "blocked" => assert!(
                matches!(stream.poll(&mut clock,||win.earliest_ns()),Err(StreamError::Commit(FirstBlockError::Transport(e))) if e.kind()==io::ErrorKind::WouldBlock)
            ),
            "admitted" => {
                assert_eq!(
                    stream.poll(&mut clock, || win.earliest_ns()).unwrap(),
                    StreamPoll::Sent
                );
                assert!(matches!(
                    stream.poll(&mut clock, || win.earliest_ns()),
                    Err(StreamError::Commit(FirstBlockError::Revoked))
                ));
            }
            "panic" => {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || stream.poll(&mut clock, || win.earliest_ns())
                ))
                .is_err());
            }
            "drop" => stream.stop(),
            _ => unreachable!(),
        }
        assert!(matches!(
            stream.poll(&mut clock, || NOW),
            Err(StreamError::Closed)
        ));
        drop(stream);
        assert_eq!(
            sends,
            usize::from(matches!(mode, "missing" | "blocked" | "admitted" | "panic"))
        );
        assert_eq!(output.subscribers(), 0);
        assert!(output.checkpoint().is_none());
        assert!(matches!(
            owner.reserve(
                &wav,
                &output,
                1,
                Graph {
                    control: &control,
                    render: &render,
                    source: SOURCE,
                    tap: TAP
                },
                &mut clock,
                NOW,
                NOW + 1,
                &cancel
            ),
            Err(cassist_engine::session::reservation::Error::Busy)
        ));
        let completion = job.decode();
        assert!(matches!(
            owner.reserve(
                &wav,
                &output,
                1,
                Graph {
                    control: &control,
                    render: &render,
                    source: SOURCE,
                    tap: TAP
                },
                &mut clock,
                NOW,
                NOW + 1,
                &cancel
            ),
            Err(cassist_engine::session::reservation::Error::Busy)
        ));
        drop(completion);
        assert!(!matches!(
            owner.reserve(
                &wav,
                &output,
                1,
                Graph {
                    control: &control,
                    render: &render,
                    source: SOURCE,
                    tap: TAP
                },
                &mut clock,
                NOW,
                NOW + 1,
                &cancel
            ),
            Err(cassist_engine::session::reservation::Error::Busy)
        ));
    }
}
