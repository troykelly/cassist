use cassist_engine::{
    fanout::{Profile, Read, Scope},
    file_source::{Error, LocalWave, MAX_READ_FRAMES},
    processing::{Domain, Permission},
    session::{
        output::{Error as OutputError, OutputLimits, SessionOutput},
        Limits,
    },
    Config, Error as ProgrammeError, Programme,
};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    num::{NonZeroU32, NonZeroUsize},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

#[path = "file_source/stream.rs"]
mod stream;

struct Fixture {
    file: File,
    path: PathBuf,
}

impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cassist-synthetic-wave-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        writer.write_all(bytes).unwrap();
        let file = File::open(&path).unwrap();
        Self { file, path }
    }

    fn open(&self) -> Result<LocalWave, Error> {
        LocalWave::from_authorized_file(self.file.try_clone().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    out.extend(id);
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    if !payload.len().is_multiple_of(2) {
        out.push(0);
    }
}

fn format(out: &mut Vec<u8>, channels: u16) {
    let align = channels * 2;
    let mut fmt = vec![];
    fmt.extend(1u16.to_le_bytes());
    fmt.extend(channels.to_le_bytes());
    fmt.extend(48_000u32.to_le_bytes());
    fmt.extend((48_000 * u32::from(align)).to_le_bytes());
    fmt.extend(align.to_le_bytes());
    fmt.extend(16u16.to_le_bytes());
    chunk(out, b"fmt ", &fmt);
}

fn riff(chunks: Vec<u8>) -> Vec<u8> {
    let mut wave = b"RIFF".to_vec();
    wave.extend((4 + chunks.len() as u32).to_le_bytes());
    wave.extend(b"WAVE");
    wave.extend(chunks);
    wave
}

fn wave(channels: u16, pcm: &[i16]) -> Vec<u8> {
    let mut chunks = vec![];
    format(&mut chunks, channels);
    chunk(&mut chunks, b"JUNK", b"odd");
    let data: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    chunk(&mut chunks, b"data", &data);
    riff(chunks)
}

fn engine(channels: usize, max_block: usize) -> Programme {
    Programme::new(
        Config {
            sample_rate: NonZeroU32::new(48_000).unwrap(),
            channels: NonZeroUsize::new(channels).unwrap(),
            max_block_frames: NonZeroUsize::new(max_block).unwrap(),
            history_blocks: NonZeroUsize::new(8).unwrap(),
            max_receivers: NonZeroUsize::new(1).unwrap(),
        },
        100,
    )
    .unwrap()
}

#[test]
fn preroll_reads_exact_descriptor_before_epoch_commit() {
    use std::sync::atomic::AtomicBool;
    let source = Fixture::new(&wave(2, &[1, 2, -16384, 8192, 3, 4]))
        .open()
        .unwrap();
    let mut sink = session_output();
    let owner = sink.id();
    let cancel = AtomicBool::new(false);
    let mut dst = [77.; 4];
    let staged = source
        .prepare_output(&sink, owner, 1)
        .unwrap()
        .preroll(&mut dst, &cancel)
        .unwrap();
    assert_eq!(staged.frames(), 2);
    assert_eq!(sink.head(), 100);
    assert!(sink.checkpoint().is_none());
    let (selection, first) = staged.commit(&mut sink).unwrap();
    assert_eq!(first.start_frame, 1);
    let mut pcm = [0.; 4];
    sink.render(owner, 100, Some(first), [None, None], &mut pcm)
        .unwrap();
    assert_eq!(pcm, [-0.5, 0.25, 3. / 32768., 4. / 32768.]);
    assert!(selection.read(3, &mut dst).unwrap().is_none());
    assert_eq!(
        source
            .prepare_output(&sink, owner, 3)
            .unwrap()
            .preroll(&mut dst, &cancel)
            .err(),
        Some(Error::NoPreroll)
    );
    let pending = source
        .prepare_output(&sink, owner, 1)
        .unwrap()
        .preroll(&mut dst, &cancel)
        .unwrap();
    cancel.store(true, Ordering::Release);
    assert_eq!(pending.commit(&mut sink).err(), Some(Error::Cancelled));
    assert_eq!(sink.head(), 102);
    assert_eq!(
        source
            .prepare_output(&sink, owner, 1)
            .unwrap()
            .preroll(&mut dst, &cancel)
            .err(),
        Some(Error::Cancelled)
    );
}

#[test]
fn precommit_owner_fences_contention_clock_graph_and_cancel() {
    use cassist_engine::{
        aes67_sdp::{Origin, Transmit},
        broadcast_clock::{self as bc, BroadcastClock, Observation},
        graph::{processing_graph, Change, NodeId, NodeKind},
        processing::{Anchor, Format, Operation, Spec},
        rtp::{Aes67Pcm, Encoding},
        session::reservation::{Error as ReserveError, Graph, Owner},
    };
    use std::sync::atomic::AtomicBool;
    let now = 100_000_000;
    let domain = bc::Domain {
        profile: bc::Profile::Aes67Ptp,
        number: 12,
        grandmaster: [2, 0, 0, 255, 254, 0, 0, 1],
        time_base: 7,
    };
    let mut clock = BroadcastClock::new(bc::Config {
        sample_rate: 48_000.try_into().unwrap(),
        max_age_ns: (now * 2).try_into().unwrap(),
        min_spacing_ns: now.try_into().unwrap(),
        horizon_frames: 5_000.try_into().unwrap(),
        max_error_ns: 100_000.try_into().unwrap(),
        max_rate_error_ppb: 1000,
    })
    .unwrap();
    let epoch = clock.arm(domain, 0).unwrap();
    for i in 0..2 {
        clock
            .observe(
                i * now,
                Observation {
                    epoch,
                    domain,
                    monotonic_ns: i * now,
                    frame: i * 4800,
                    network_ns: 1_000_000_000 + i * now,
                    error_ns: 0,
                    locked: true,
                    traceable: true,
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
        Aes67Pcm::new(Encoding::L16, 98, 48_000, 2, 48).unwrap(),
        0,
        &mut clock,
        epoch,
        now,
    )
    .unwrap();
    let scope = Scope {
        domain: Domain(4),
        permission: Permission(3),
    };
    let mut output = session_output();
    let owner = Owner::new(tx, scope, Profile::l16(&[0, 1]).unwrap()).unwrap();
    let wrong_target = Owner::new(
        tx,
        Scope {
            permission: Permission(5),
            ..scope
        },
        Profile::l16(&[0, 1]).unwrap(),
    )
    .unwrap();
    let (mut control, mut render) = processing_graph(scope.domain, 2).unwrap();
    let (source, tap) = (NodeId(1), NodeId(2));
    let nodes = [
        Change::Add(source, NodeKind::Source),
        Change::Add(tap, NodeKind::Output),
        Change::Connect(source, tap),
    ];
    let specs = [
        Spec {
            node: source,
            permission: scope.permission,
            operation: Operation::Source {
                format: Format {
                    rate: 48_000.try_into().unwrap(),
                    channels: 2,
                },
                anchor: Anchor {
                    epoch: 1,
                    programme_frame: 100,
                    content_frame: 1,
                },
            },
        },
        Spec {
            node: tap,
            permission: scope.permission,
            operation: Operation::Output,
        },
    ];
    control.submit(0, &nodes, &specs).unwrap();
    let wav = Fixture::new(&wave(2, &[0, 0, 32767, -32768]))
        .open()
        .unwrap();
    let cancelled = AtomicBool::new(false);
    let fresh = AtomicBool::new(false);
    macro_rules! graph {
        () => {
            Graph {
                control: &control,
                render: &render,
                source,
                tap,
            }
        };
    }
    let deadline = now + 2000;
    assert_eq!(
        owner
            .reserve(
                &wav,
                &output,
                1,
                graph!(),
                &mut clock,
                now,
                deadline,
                &fresh
            )
            .err(),
        Some(ReserveError::Graph)
    );
    render.begin_block();
    assert_eq!(
        wrong_target
            .reserve(
                &wav,
                &output,
                1,
                graph!(),
                &mut clock,
                now,
                deadline,
                &fresh
            )
            .err(),
        Some(ReserveError::Target)
    );
    let held = owner
        .reserve(
            &wav,
            &output,
            1,
            graph!(),
            &mut clock,
            now,
            deadline,
            &cancelled,
        )
        .unwrap();
    cancelled.store(true, Ordering::Release);
    assert_eq!(
        owner
            .reserve(
                &wav,
                &output,
                1,
                graph!(),
                &mut clock,
                now,
                deadline,
                &fresh
            )
            .err(),
        Some(ReserveError::Busy)
    );
    let mut pcm = [0.; 4];
    assert_eq!(
        held.preroll(&mut pcm, || now).err(),
        Some(ReserveError::Cancelled)
    );
    let overdue = owner
        .reserve(
            &wav,
            &output,
            1,
            graph!(),
            &mut clock,
            now,
            deadline,
            &fresh,
        )
        .unwrap();
    let mut stamps = [now, deadline].into_iter();
    assert_eq!(
        overdue.preroll(&mut pcm, || stamps.next().unwrap()).err(),
        Some(ReserveError::Expired)
    );
    let ready = owner
        .reserve(
            &wav,
            &output,
            1,
            graph!(),
            &mut clock,
            now,
            deadline,
            &fresh,
        )
        .unwrap()
        .preroll(&mut pcm, || now)
        .unwrap();
    ready.validate(&output, graph!(), &mut clock, now).unwrap();
    assert_eq!(
        ready.validate(&output, graph!(), &mut clock, now - 1),
        Err(ReserveError::ClockRegressed)
    );
    output.reset_receivers(output.id()).unwrap();
    assert_eq!(
        ready.validate(&output, graph!(), &mut clock, now),
        Err(ReserveError::Target)
    );
    drop(ready);
    let ready = owner
        .reserve(
            &wav,
            &output,
            1,
            graph!(),
            &mut clock,
            now,
            deadline,
            &fresh,
        )
        .unwrap()
        .preroll(&mut pcm, || now)
        .unwrap();
    clock.suspend(epoch, now).unwrap();
    assert!(matches!(
        ready.validate(&output, graph!(), &mut clock, now),
        Err(ReserveError::Clock(_))
    ));
    control.submit(1, &[], &specs).unwrap();
    assert_eq!(
        ready.validate(&output, graph!(), &mut clock, now),
        Err(ReserveError::Graph)
    );
    assert_eq!(
        ready.validate(&output, graph!(), &mut clock, deadline),
        Err(ReserveError::Expired)
    );
    assert_eq!(output.head(), 100);
    assert!(output.checkpoint().is_none());
}

fn session_output() -> SessionOutput {
    session_output_with_block(2)
}

fn session_output_with_block(max_block: usize) -> SessionOutput {
    session_output_at(max_block, 100)
}

fn session_output_at(max_block: usize, start: u64) -> SessionOutput {
    let u = |v| NonZeroU32::new(v).unwrap();
    let n = |v| NonZeroUsize::new(v).unwrap();
    SessionOutput::new(
        Limits {
            programme: Config {
                sample_rate: u(48_000),
                channels: n(2),
                max_block_frames: n(max_block),
                history_blocks: n(8),
                max_receivers: n(1),
            },
            max_fade_frames: u(4),
            recovery_frames: u(1),
            max_announcements: n(1),
            max_clip_frames: n(4),
            attack_frames: u(1),
            release_frames: u(1),
        },
        OutputLimits {
            scope: Scope {
                domain: Domain(4),
                permission: Permission(3),
            },
            history_blocks: n(4),
        },
        start,
        &[Profile::l16(&[0, 1]).unwrap()],
    )
    .unwrap()
}

#[test]
fn first_block_udp_loopback_and_final_fences() {
    use cassist_engine::{
        aes67_sdp::{Origin, Transmit},
        broadcast_clock::{self as bc, BroadcastClock, Observation},
        graph::{processing_graph, Change, NodeId, NodeKind},
        processing::{Anchor, Format, Operation, Spec},
        rtp::{Aes67Pcm, Encoding, Packet},
        session::reservation::{
            Error as ReserveError, FirstBlockError, Graph, HandoffFence, Owner,
        },
    };
    use std::{io, net::UdpSocket, sync::atomic::AtomicBool};

    let now = 100_000_000;
    let deadline = now + 50_000;
    let domain = bc::Domain {
        profile: bc::Profile::Aes67Ptp,
        number: 3,
        grandmaster: [2, 0, 0, 255, 254, 0, 0, 1],
        time_base: 1,
    };
    let scope = Scope {
        domain: Domain(4),
        permission: Permission(3),
    };
    let (source, tap) = (NodeId(1), NodeId(2));
    let mut samples = [0i16; 98];
    samples[0..2].copy_from_slice(&[10, -10]);
    samples[2..4].copy_from_slice(&[-32768, 32767]);
    samples[96..98].copy_from_slice(&[15, -15]);
    let wav = Fixture::new(&wave(2, &samples)).open().unwrap();

    for scenario in [
        "success", "revoked", "late", "clock", "blocked", "drop", "short", "timer", "graph",
    ] {
        let mut clock = BroadcastClock::new(bc::Config {
            sample_rate: 48_000.try_into().unwrap(),
            max_age_ns: (2 * now).try_into().unwrap(),
            min_spacing_ns: now.try_into().unwrap(),
            horizon_frames: 5_000.try_into().unwrap(),
            max_error_ns: 100_000.try_into().unwrap(),
            max_rate_error_ppb: 1000,
        })
        .unwrap();
        let epoch = clock.arm(domain, 0).unwrap();
        for i in 0..2 {
            clock
                .observe(
                    i * now,
                    Observation {
                        epoch,
                        domain,
                        monotonic_ns: i * now,
                        frame: i * 4800,
                        network_ns: 1_000_000_000 + i * now,
                        error_ns: 0,
                        locked: true,
                        traceable: true,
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
            Aes67Pcm::new(Encoding::L16, 98, 48_000, 2, 48).unwrap(),
            17,
            &mut clock,
            epoch,
            now,
        )
        .unwrap();
        let owner = Owner::new(tx, scope, Profile::l16(&[0, 1]).unwrap()).unwrap();
        let mut output = session_output_with_block(48);
        if scenario == "timer" {
            output
                .schedule(output.id(), 140, 4.try_into().unwrap(), None)
                .unwrap();
        }
        let (mut control, mut render) = processing_graph(scope.domain, 48).unwrap();
        let nodes = [
            Change::Add(source, NodeKind::Source),
            Change::Add(tap, NodeKind::Output),
            Change::Connect(source, tap),
        ];
        let specs = [
            Spec {
                node: source,
                permission: scope.permission,
                operation: Operation::Source {
                    format: Format {
                        rate: 48_000.try_into().unwrap(),
                        channels: 2,
                    },
                    anchor: Anchor {
                        epoch: 8,
                        programme_frame: 100,
                        content_frame: 1,
                    },
                },
            },
            Spec {
                node: tap,
                permission: scope.permission,
                operation: Operation::Output,
            },
        ];
        control.submit(0, &nodes, &specs).unwrap();
        render.begin_block();
        let mut dst = [0.; 96];
        let cancel = AtomicBool::new(false);
        let fence = HandoffFence::default();
        let len = if scenario == "short" { 94 } else { 96 };
        let ready = owner
            .reserve(
                &wav,
                &output,
                1,
                Graph {
                    control: &control,
                    render: &render,
                    source,
                    tap,
                },
                &mut clock,
                now,
                deadline,
                &cancel,
            )
            .unwrap()
            .preroll(&mut dst[..len], || now)
            .unwrap();
        if scenario == "graph" {
            control.submit(1, &[], &specs).unwrap();
        }
        let committed = ready.commit_first(
            &mut output,
            &control,
            &mut render,
            (source, tap),
            &mut clock,
            now,
            &fence,
            7,
            65534,
        );
        let active = match scenario {
            "short" | "timer" => {
                assert!(matches!(committed, Err(FirstBlockError::Block)));
                continue;
            }
            "graph" => {
                assert!(matches!(
                    committed,
                    Err(FirstBlockError::Reservation(ReserveError::Graph))
                ));
                continue;
            }
            _ => committed.unwrap(),
        };
        if scenario == "drop" {
            drop(active);
            assert_eq!(output.subscribers(), 0);
            assert!(output.checkpoint().is_none());
            continue;
        }
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dst = rx.local_addr().unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.set_nonblocking(true).unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        if scenario == "clock" {
            clock.suspend(epoch, now).unwrap();
        }
        let mut reads = 0;
        let mut sends = 0;
        let result = active.handoff(
            &mut clock,
            || {
                reads += 1;
                if reads == 3 && scenario == "revoked" {
                    assert!(fence.revoke());
                }
                if reads == 3 && scenario == "late" {
                    return deadline;
                }
                now
            },
            |data| {
                sends += 1;
                assert!(!fence.revoke(), "one send already held the permit");
                if scenario == "blocked" {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                let mut packet = [0; 204];
                packet[..12].copy_from_slice(data.header());
                packet[12..].copy_from_slice(data.payload());
                assert_eq!(tx.send_to(&packet, dst)?, packet.len());
                Ok(())
            },
        );
        let mut bytes = [0; 256];
        match scenario {
            "success" => {
                result.unwrap();
                let size = rx.recv(&mut bytes).unwrap();
                let packet = Packet::parse(&bytes[..size]).unwrap();
                assert_eq!(&bytes[2..4], &65534u16.to_be_bytes());
                assert_eq!(&bytes[4..8], &48117u32.to_be_bytes());
                assert_eq!(&bytes[8..12], &7u32.to_be_bytes());
                assert_eq!(packet.payload.len(), 192);
                assert_eq!(&packet.payload[..4], &[0x80, 0, 0x7f, 0xff]);
                assert_eq!(&packet.payload[188..], &[0, 15, 0xff, 0xf1]);
                assert_eq!(sends, 1);
            }
            "revoked" => assert!(matches!(result, Err(FirstBlockError::Revoked))),
            "late" => assert!(matches!(
                result,
                Err(FirstBlockError::Reservation(ReserveError::Expired))
            )),
            "clock" => assert!(matches!(result, Err(FirstBlockError::Rtp(_)))),
            "blocked" => assert!(
                matches!(result, Err(FirstBlockError::Transport(ref e)) if e.kind() == io::ErrorKind::WouldBlock)
            ),
            _ => unreachable!(),
        }
        assert!(fence.revoke());
        assert_eq!(
            sends,
            usize::from(matches!(scenario, "success" | "blocked"))
        );
        rx.set_nonblocking(true).unwrap();
        assert_eq!(
            rx.recv(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(output.head(), 148);
        assert_eq!(output.subscribers(), 0);
        assert!(output.checkpoint().is_none());
    }
}

#[test]
fn exact_wave_seek_reaches_session_output_with_continuous_clock() {
    let wave = Fixture::new(&wave(2, &[1024, -1024, -16384, 8192, 16384, 0]))
        .open()
        .unwrap();
    let mut sink = session_output();
    let owner = sink.id();
    let endpoint = sink.endpoint(0).unwrap();
    let initial = wave
        .prepare_output(&sink, owner, 0)
        .unwrap()
        .commit(&mut sink)
        .unwrap();
    let seek = wave.prepare_output(&sink, owner, 2).unwrap();
    let mut render = [99.; 4];
    assert_eq!(
        sink.render(owner, 100, None, [None, None], &mut render)
            .unwrap()
            .rendered
            .frames,
        100..102
    );
    let Read::Block(silence) = sink.next(owner, endpoint).unwrap() else {
        panic!("expected gap output")
    };
    assert_eq!(silence.bytes, &[0; 8]);
    assert!(sink.checkpoint().is_none());
    let selected = seek.commit(&mut sink).unwrap();
    let mut input = [77.; 4];
    let stale = initial.read(0, &mut input).unwrap().unwrap();
    assert_eq!(
        sink.render(owner, 102, Some(stale), [None, None], &mut render),
        Err(OutputError::Session(
            cassist_engine::session::Error::Programme(ProgrammeError::StaleContent)
        ))
    );
    assert_eq!(sink.head(), 102);
    assert_eq!(render, [0.; 4]);
    let decoded = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                assert_eq!(
                    selected.read(2, &mut [0.; 6]).err(),
                    Some(Error::InvalidBlock)
                );
                selected.read(2, &mut input).unwrap().unwrap()
            })
            .join()
            .unwrap()
    });
    assert_eq!(decoded.samples, &[0.5, 0.]);
    assert_eq!(
        sink.render(owner, 102, Some(decoded), [None, None], &mut render[..2])
            .unwrap()
            .rendered
            .frames,
        102..103
    );
    assert!(selected.read(3, &mut input).unwrap().is_none());
    let Read::Block(block) = sink.next(owner, endpoint).unwrap() else {
        panic!("expected PCM")
    };
    assert_eq!(block.frames, 102..103);
    assert_eq!(block.bytes, &[0x40, 0, 0, 0]);
    assert!(
        sink.checkpoint().is_none(),
        "render and next are not presentation"
    );
    sink.presented(owner, endpoint, 100..103).unwrap();
    assert_eq!(sink.checkpoint().unwrap().next_source_frame, 3);
    assert_eq!(sink.checkpoint().unwrap().confirmed_frames, 1);
    assert_eq!(sink.payload_capacity_bytes(), 4 * 2 * 2 * 2);
}

#[test]
fn cancelled_stale_or_unauthorized_wave_preparation_cannot_select() {
    let stereo = Fixture::new(&wave(2, &[1024, 2048, -1024, -2048]))
        .open()
        .unwrap();
    let mono = Fixture::new(&wave(1, &[0])).open().unwrap();
    let mut sink = session_output();
    let mut replacement = session_output();
    let owner = sink.id();
    let other = replacement.id();
    assert_eq!(
        mono.prepare_output(&sink, owner, 0).err(),
        Some(Error::DomainMismatch)
    );
    assert_eq!(
        stereo.prepare_output(&sink, owner, 3).err(),
        Some(Error::InvalidPosition)
    );
    assert_eq!(
        stereo.prepare_output(&sink, other, 0).err(),
        Some(Error::Output(OutputError::Session(
            cassist_engine::session::Error::WrongOwner
        )))
    );
    let initial = stereo
        .prepare_output(&sink, owner, 0)
        .unwrap()
        .commit(&mut sink)
        .unwrap();
    {
        let _cancelled = stereo.prepare_output(&sink, owner, 1).unwrap();
    }
    let mut scratch = [0.; 2];
    let mut pcm = [0.; 2];
    let first = initial.read(0, &mut scratch).unwrap().unwrap();
    sink.render(owner, 100, Some(first), [None, None], &mut pcm)
        .unwrap();
    let pending = stereo.prepare_output(&sink, owner, 0).unwrap();
    let wrong_output = stereo.prepare_output(&sink, owner, 0).unwrap();
    assert_eq!(
        wrong_output.commit(&mut replacement).err(),
        Some(Error::Output(OutputError::Session(
            cassist_engine::session::Error::WrongOwner
        )))
    );
    let current = stereo
        .prepare_output(&sink, owner, 1)
        .unwrap()
        .commit(&mut sink)
        .unwrap();
    assert_eq!(
        pending.commit(&mut sink).err(),
        Some(Error::StalePreparation)
    );
    let after_stop = stereo.prepare_output(&sink, owner, 1).unwrap();
    let second = current.read(1, &mut scratch).unwrap().unwrap();
    sink.render(owner, 101, Some(second), [None, None], &mut pcm)
        .unwrap();
    sink.stop(owner).unwrap();
    assert_eq!(
        after_stop.commit(&mut sink).err(),
        Some(Error::Output(OutputError::Session(
            cassist_engine::session::Error::Ended
        )))
    );
    assert_eq!(sink.head(), 102);
    assert_eq!(sink.subscribers(), 0);
}

#[test]
fn decoded_pcm_seeks_and_switches_without_resetting_programme_time() {
    let source = Fixture::new(&wave(2, &[-32768, 32767, -16384, 8192, 16384, 0]));
    let source = source.open().unwrap();
    assert_eq!(
        (
            source.channels(),
            source.sample_rate().get(),
            source.frames()
        ),
        (2, 48_000, 3)
    );
    let mut programme = engine(2, 2);
    let cohort = programme.arm(NonZeroUsize::new(1).unwrap()).unwrap();
    let first = source.select(&mut programme, 0).unwrap();
    let mut decoded = [9.0; 4];
    let mut output = [9.0; 4];
    let block = first.read(0, &mut decoded).unwrap().unwrap();
    assert_eq!(
        programme.render(Some(block), &mut output).unwrap(),
        100..102
    );
    assert_eq!(output, [-1.0, 32767.0 / 32768.0, -0.5, 0.25]);
    assert!(programme.checkpoint().is_none());
    programme.presented(cohort, 0, 100..102).unwrap();
    assert_eq!(programme.checkpoint().unwrap().next_source_frame, 2);

    assert_eq!(programme.render(None, &mut output).unwrap(), 102..104);
    assert_eq!(output, [0.0; 4]);
    let seek = source.select(&mut programme, 2).unwrap();
    let late = first.read(2, &mut decoded).unwrap().unwrap();
    assert_eq!(
        programme.render(Some(late), &mut output[..2]),
        Err(ProgrammeError::StaleContent)
    );
    let block = seek.read(2, &mut decoded).unwrap().unwrap();
    assert_eq!(block.samples, &[0.5, 0.0]);
    assert_eq!(
        programme.render(Some(block), &mut output[..2]).unwrap(),
        104..105
    );
    assert!(seek.read(3, &mut decoded).unwrap().is_none());
    assert_eq!(programme.render(None, &mut output[..2]).unwrap(), 105..106);
    assert_eq!(
        seek.read(4, &mut decoded).err(),
        Some(Error::InvalidPosition)
    );
    programme.presented(cohort, 0, 102..106).unwrap();
    assert_eq!(programme.checkpoint().unwrap().confirmed_frames, 1);

    let next = Fixture::new(&wave(2, &[0, -32768])).open().unwrap();
    let switched = next.select(&mut programme, 0).unwrap();
    let block = switched.read(0, &mut decoded).unwrap().unwrap();
    assert_eq!(
        programme.render(Some(block), &mut output[..2]).unwrap(),
        106..107
    );
    assert_eq!(output[..2], [0.0, -1.0]);
}

#[test]
fn reads_granted_descriptor_not_replaced_path_and_rejects_wrong_domain() {
    let original = Fixture::new(&wave(1, &[8192]));
    let replacement = Fixture::new(&wave(1, &[-8192]));
    fs::rename(&replacement.path, &original.path).unwrap();
    let source = original.open().unwrap();
    assert_eq!(
        source.select(&mut engine(2, 1), 0).err(),
        Some(Error::DomainMismatch)
    );
    let mut programme = engine(1, 1);
    assert_eq!(
        source.select(&mut programme, 2).err(),
        Some(Error::InvalidPosition)
    );
    let selected = source.select(&mut programme, 0).unwrap();
    let mut decoded = [0.0];
    assert_eq!(
        selected.read(0, &mut decoded).unwrap().unwrap().samples,
        &[0.25]
    );
    let directory = File::open(std::env::temp_dir()).unwrap();
    assert_eq!(
        LocalWave::from_authorized_file(directory).err(),
        Some(Error::NotRegularFile)
    );
}

#[test]
fn over_limit_work_fails_before_decode() {
    let source = Fixture::new(&wave(1, &vec![42; MAX_READ_FRAMES + 1]))
        .open()
        .unwrap();
    let selected = source
        .select(&mut engine(1, MAX_READ_FRAMES + 1), 0)
        .unwrap();
    let mut decoded = vec![9.0; MAX_READ_FRAMES + 1];
    assert_eq!(
        selected.read(0, &mut decoded).err(),
        Some(Error::InvalidBlock)
    );
    assert!(decoded.iter().all(|&s| s == 9.0));
    assert_eq!(
        selected
            .read(0, &mut decoded[..MAX_READ_FRAMES])
            .unwrap()
            .unwrap()
            .samples
            .len(),
        MAX_READ_FRAMES
    );
    let narrow = source.select(&mut engine(1, 1), 0).unwrap();
    assert_eq!(
        narrow.read(0, &mut decoded[..2]).err(),
        Some(Error::InvalidBlock)
    );

    let mut chunks = vec![];
    format(&mut chunks, 1);
    for _ in 0..1024 {
        chunk(&mut chunks, b"JUNK", b"");
    }
    chunk(&mut chunks, b"data", b"");
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::ChunkLimit)
    );
}

#[test]
fn rejects_malformed_unsupported_and_truncated_wave() {
    let base = wave(2, &[1, 2]);
    for len in 0..base.len() {
        assert_eq!(
            Fixture::new(&base[..len]).open().err(),
            Some(Error::Truncated)
        );
    }
    for (offset, byte, reason) in [
        (0, b'X', Error::Unsupported),
        (8, b'X', Error::Unsupported),
        (20, 3, Error::Unsupported), // codec tag
        (24, 0, Error::Malformed),   // sample rate contradicts byte rate
        (28, 1, Error::Malformed),   // byte rate
        (32, 2, Error::Malformed),   // alignment
        (34, 24, Error::Unsupported),
        (52, 3, Error::Malformed), // data ends in a partial frame
        (53, 1, Error::Malformed), // chunk exceeds RIFF bounds
    ] {
        let mut bad = base.clone();
        bad[offset] = byte;
        assert_eq!(
            Fixture::new(&bad).open().err(),
            Some(reason),
            "offset {offset}"
        );
    }
    let mut chunks = vec![];
    chunk(&mut chunks, b"data", b"");
    format(&mut chunks, 1);
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::Malformed)
    );

    let mut chunks = vec![];
    format(&mut chunks, 1);
    chunk(&mut chunks, b"data", b"");
    chunk(&mut chunks, b"data", b"");
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::Malformed)
    );

    let mut chunks = vec![];
    format(&mut chunks, 1);
    chunk(&mut chunks, b"JUNK", b"odd");
    chunks.pop(); // missing pad byte, but RIFF length matches the file
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::Malformed)
    );
}

#[test]
fn short_read_does_not_publish_partial_samples_or_private_file_details() {
    let fixture = Fixture::new(&wave(1, &[1, 2, 3]));
    let source = fixture.open().unwrap();
    let selected = source.select(&mut engine(1, 3), 0).unwrap();
    let length = fixture.file.metadata().unwrap().len();
    OpenOptions::new()
        .write(true)
        .open(&fixture.path)
        .unwrap()
        .set_len(length - 1)
        .unwrap();
    let mut decoded = [9.0; 3];
    let error = selected.read(0, &mut decoded).err().unwrap();
    assert_eq!(error, Error::Truncated);
    assert_eq!(decoded, [9.0; 3]);
    assert_eq!(format!("{error:?}"), "Truncated");
}
