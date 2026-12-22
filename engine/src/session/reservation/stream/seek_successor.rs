use super::*;
use crate::{
    aes67_sdp::{Origin, Transmit},
    broadcast_clock::{
        self as bc,
        ptp::{Admission, Capture, Servo, Source},
    },
    fanout::{Profile, Scope},
    file_source::SealedLocalWave,
    graph::{processing_graph, Change, NodeKind},
    processing::{Domain, Format, Operation, Permission, Spec},
    rtp::{Aes67Pcm, Encoding},
    session::{output::OutputLimits, reservation::Owner, Limits},
    Config,
};
use nix::{
    fcntl::{fcntl, FcntlArg, SealFlag},
    sys::memfd::{memfd_create, MFdFlags},
};
use std::{fs::File, io::Write, os::fd::AsRawFd, time::Duration};

const START: u64 = 5280;
const NOW: u64 = 100_000_100;
const GAP: u64 = 1_100_000;
const SCOPE: Scope = Scope {
    domain: Domain(4),
    permission: Permission(3),
};
const SOURCE: NodeId = NodeId(1);
const TAP: NodeId = NodeId(2);
const BUDGET: Budget = Budget {
    min_lead_ns: 1_000_000,
    max_lead_ns: 3_000_000,
    wire_delay_ns: 50_000,
    monotonic_delay_ns: 51_000,
    read_error_ns: 11,
};

fn clock() -> (BroadcastClock, Admission) {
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
        sample_rate: 48_000.try_into().unwrap(),
        min_spacing_ns: 100_000_000.try_into().unwrap(),
        max_age_ns: 200_000_000.try_into().unwrap(),
        horizon_frames: 4800.try_into().unwrap(),
        max_rate_error_ppb: 1000,
        max_error_ns: 5000.try_into().unwrap(),
    })
    .unwrap();
    let admission = Admission::arm(&mut clock, source, 0).unwrap();
    for index in 0..2 {
        let at = index * 100_000_000;
        admission
            .submit(
                &mut clock,
                at + 100,
                Capture {
                    epoch: admission.epoch(),
                    source,
                    servo: Servo::LockedFollower,
                    ptp_timescale: true,
                    time_traceable: true,
                    frequency_traceable: true,
                    hardware_timestamping: true,
                    before_ns: at,
                    after_ns: at + 100,
                    frame: index * 4800,
                    phc_tai_ns: 1_000_000_000 + at,
                    offset_ns: -50,
                    clock_error_ns: 100.try_into().unwrap(),
                    latch_error_ns: 50.try_into().unwrap(),
                },
            )
            .unwrap();
    }
    (clock, admission)
}

fn output(profile: Profile) -> SessionOutput {
    SessionOutput::new(
        Limits {
            programme: Config {
                sample_rate: 48_000.try_into().unwrap(),
                channels: 2.try_into().unwrap(),
                max_block_frames: FRAMES.try_into().unwrap(),
                history_blocks: 8.try_into().unwrap(),
                max_receivers: 1.try_into().unwrap(),
            },
            max_fade_frames: 4.try_into().unwrap(),
            recovery_frames: 1.try_into().unwrap(),
            max_announcements: 1.try_into().unwrap(),
            max_clip_frames: 4.try_into().unwrap(),
            attack_frames: 1.try_into().unwrap(),
            release_frames: 1.try_into().unwrap(),
        },
        OutputLimits {
            scope: SCOPE,
            history_blocks: 4.try_into().unwrap(),
        },
        START,
        &[profile],
    )
    .unwrap()
}

fn sealed_ramp() -> SealedLocalWave {
    const FRAMES: i16 = 192;
    const BYTES: u32 = FRAMES as u32 * 4;
    let mut wav = File::from(
        memfd_create(
            "synthetic-seek-successor",
            MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
        )
        .unwrap(),
    );
    wav.write_all(b"RIFF").unwrap();
    wav.write_all(&(BYTES + 36).to_le_bytes()).unwrap();
    wav.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0").unwrap();
    wav.write_all(&48_000_u32.to_le_bytes()).unwrap();
    wav.write_all(&192_000_u32.to_le_bytes()).unwrap();
    wav.write_all(b"\x04\0\x10\0data").unwrap();
    wav.write_all(&BYTES.to_le_bytes()).unwrap();
    for frame in 0..FRAMES {
        wav.write_all(&frame.to_le_bytes()).unwrap();
        wav.write_all(&(-frame).to_le_bytes()).unwrap();
    }
    fcntl(
        &wav,
        FcntlArg::F_ADD_SEALS(
            SealFlag::F_SEAL_WRITE | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_SHRINK,
        ),
    )
    .unwrap();
    let read = File::open(format!("/proc/self/fd/{}", wav.as_raw_fd())).unwrap();
    SealedLocalWave::from_file(read, u64::from(BYTES + 44).try_into().unwrap()).unwrap()
}

#[test]
fn seek_stop_releases_mapping_for_real_same_graph_successor() {
    const SEEK: u64 = 80;
    let wav = sealed_ramp();
    let (mut clock, admission) = clock();
    let profile = Profile::l16(&[0, 1]).unwrap();
    let target = Transmit::new(
        Origin {
            session: 1,
            revision: 1,
            address: "192.0.2.1".parse().unwrap(),
        },
        "239.1.2.3:5004".parse().unwrap(),
        Aes67Pcm::new(Encoding::L16, 98, 48_000, 2, FRAMES).unwrap(),
        17,
        &mut clock,
        admission.epoch(),
        NOW,
    )
    .unwrap();
    let owner = Owner::new(target, SCOPE, profile).unwrap();
    let (mut control, mut render) = processing_graph(SCOPE.domain, FRAMES).unwrap();
    let compiled = Anchor {
        epoch: 8,
        programme_frame: START,
        content_frame: 1,
    };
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
                            rate: 48_000.try_into().unwrap(),
                            channels: 2,
                        },
                        anchor: compiled,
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
    let binding = render.begin_block().sources()[0].binding;
    let at = window::packet_window(&mut clock, admission.epoch(), NOW, START, BUDGET)
        .unwrap()
        .earliest_ns();
    fn start(fence: &HandoffFence, ssrc: u32) -> StreamStart<'_> {
        StreamStart {
            fence,
            budget: BUDGET,
            min_gap_ns: GAP.try_into().unwrap(),
            ssrc,
            sequence: 100,
        }
    }
    let cancel = AtomicBool::new(false);
    let fence = HandoffFence::default();
    let mut first = output(profile);
    let mut prefix = [0.; SAMPLES];
    let mut sent = Vec::new();
    {
        let ready = owner
            .reserve(
                wav.wave(),
                &first,
                compiled.content_frame,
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
            .preroll(&mut prefix, || NOW)
            .unwrap();
        let mut stream = ready
            .start_stream(
                &mut first,
                &control,
                &mut render,
                (SOURCE, TAP),
                &mut clock,
                NOW,
                start(&fence, 7),
                |packet| {
                    sent.push(i16::from_be_bytes(
                        packet.payload()[..2].try_into().unwrap(),
                    ));
                    Ok(())
                },
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let cut = START + FRAMES as u64;
        let staged = stream
            .seek_work(cut, SEEK)
            .unwrap()
            .stage(&cancel, deadline)
            .unwrap();
        let job = stream.request_decode().unwrap().unwrap();
        stream.receive(job.decode()).unwrap();
        assert_eq!(stream.poll(&mut clock, || at).unwrap(), StreamPoll::Sent);
        assert_eq!(
            stream
                .poll_owner(
                    &mut clock,
                    || Some(at + GAP),
                    |programme| {
                        assert_eq!(programme, cut);
                        Some((staged, |apply: &mut SeekApply<'_>| {
                            assert!(apply(deadline, &Instant::now));
                        }))
                    }
                )
                .unwrap(),
            StreamPoll::Sent
        );
        stream.stop();
    }
    assert_eq!(sent, [1, SEEK as i16]);
    assert!(fence.revoked());
    assert!(!owner.reserved_in_fixture());
    assert_eq!(first.head(), START + 2 * FRAMES as u64);
    assert_eq!(render.effective_anchor(binding), Some(compiled));

    // A fresh output at the compiled start, not a rewind of the retired output.
    // No graph submission or activation replaces the binding after the seek.
    let mut next = output(profile);
    let next_fence = HandoffFence::default();
    let mut next_prefix = [0.; SAMPLES];
    let mut next_sample = None;
    // The original programme-frame window still admits this independent
    // synthetic successor; never rewind the monotonic clock or reuse SSRC.
    let next_at = at + GAP;
    let ready = owner
        .reserve(
            wav.wave(),
            &next,
            compiled.content_frame,
            Graph {
                control: &control,
                render: &render,
                source: SOURCE,
                tap: TAP,
            },
            &mut clock,
            next_at,
            next_at + 1,
            &cancel,
        )
        .unwrap()
        .preroll(&mut next_prefix, || next_at)
        .unwrap();
    let mut successor = ready
        .start_stream(
            &mut next,
            &control,
            &mut render,
            (SOURCE, TAP),
            &mut clock,
            next_at,
            start(&next_fence, 8),
            |packet| {
                next_sample = Some(i16::from_be_bytes(
                    packet.payload()[..2].try_into().unwrap(),
                ));
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        successor.poll(&mut clock, || next_at).unwrap(),
        StreamPoll::Sent
    );
    drop(successor);
    assert_eq!(next_sample, Some(1));
    assert_eq!(render.current_sources()[0].binding, binding);
}
