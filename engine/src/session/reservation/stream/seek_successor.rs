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

pub(super) const START: u64 = 5280;
pub(super) const NOW: u64 = 100_000_100;
const GAP: u64 = 500_000;
const PERIOD: u64 = 1_000_000;
pub(super) const COMPILED: Anchor = Anchor {
    epoch: 8,
    programme_frame: START,
    content_frame: 1,
};
pub(super) const SCOPE: Scope = Scope {
    domain: Domain(4),
    permission: Permission(3),
};
pub(super) const SOURCE: NodeId = NodeId(1);
pub(super) const TAP: NodeId = NodeId(2);
pub(super) const BUDGET: Budget = Budget {
    min_lead_ns: 1_000_000,
    max_lead_ns: 3_000_000,
    wire_delay_ns: 50_000,
    monotonic_delay_ns: 51_000,
    read_error_ns: 11,
};

fn source() -> Source {
    Source {
        ifindex: 10.try_into().unwrap(),
        phc_index: 0,
        generation: 1.try_into().unwrap(),
        domain: bc::Domain {
            profile: bc::Profile::Aes67Ptp,
            number: 12,
            grandmaster: [1; 8],
            time_base: 7,
        },
    }
}

const CAPTURE_NS: u64 = 62_500_000;
/// Media frames per `CAPTURE_NS` of CLOCK_MONOTONIC: no rate error, and the
/// slowest and fastest clocks that `BroadcastClock` can accept (0.1%).
pub(super) const NOMINAL: u64 = 3000;
pub(super) const SLOWEST: u64 = 2997;
pub(super) const FASTEST: u64 = 3003;

/// Synthetic capture `index`, readable 100 ns after it was taken.
pub(super) fn capture(epoch: bc::Epoch, index: u64, rate: u64) -> Capture {
    let at = index * CAPTURE_NS;
    let frame = index * rate;
    Capture {
        epoch,
        source: source(),
        servo: Servo::LockedFollower,
        ptp_timescale: true,
        time_traceable: true,
        frequency_traceable: true,
        hardware_timestamping: true,
        before_ns: at,
        after_ns: at + 100,
        frame,
        phc_tai_ns: 1_000_000_000 + frame * 62_500 / 3,
        offset_ns: -50,
        clock_error_ns: 100.try_into().unwrap(),
        latch_error_ns: 50.try_into().unwrap(),
    }
}

pub(super) fn clock(rate: u64) -> (BroadcastClock, Admission) {
    // A clock that admits the full rate error must reserve its phase drift.
    let (max_rate_error_ppb, max_error_ns) = if rate == NOMINAL {
        (1000, 5000)
    } else {
        (1_000_000, 900_000)
    };
    let mut clock = BroadcastClock::new(bc::Config {
        sample_rate: 48_000.try_into().unwrap(),
        min_spacing_ns: CAPTURE_NS.try_into().unwrap(),
        max_age_ns: 200_000_000.try_into().unwrap(),
        horizon_frames: 9600.try_into().unwrap(),
        max_rate_error_ppb,
        max_error_ns: max_error_ns.try_into().unwrap(),
    })
    .unwrap();
    let admission = Admission::arm(&mut clock, source(), 0).unwrap();
    for index in 0..2 {
        let sample = capture(admission.epoch(), index, rate);
        admission
            .submit(&mut clock, sample.after_ns, sample)
            .unwrap();
    }
    (clock, admission)
}

pub(super) fn target(clock: &mut BroadcastClock, admission: &Admission, profile: Profile) -> Owner {
    let target = Transmit::new(
        Origin {
            session: 1,
            revision: 1,
            address: "192.0.2.1".parse().unwrap(),
        },
        "239.1.2.3:5004".parse().unwrap(),
        Aes67Pcm::new(Encoding::L16, 98, 48_000, 2, FRAMES).unwrap(),
        17,
        clock,
        admission.epoch(),
        NOW,
    )
    .unwrap();
    Owner::new(target, SCOPE, profile).unwrap()
}

pub(super) fn graph() -> (ProcessingControl, ProcessingRender) {
    let (mut control, render) = processing_graph(SCOPE.domain, FRAMES).unwrap();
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
                        anchor: COMPILED,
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
    (control, render)
}

pub(super) fn output(profile: Profile) -> SessionOutput {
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

#[test]
fn delivery_only_rejoin_cannot_restore_a_stale_reservation_at_the_same_head() {
    let profile = Profile::l16(&[0, 1]).unwrap();
    let mut out = output(profile);
    let owner = out.id();
    let original = out.reservation_roster(SCOPE, profile).unwrap();
    let endpoint = out.endpoint(0).unwrap();
    out.claim_rtp(owner, endpoint, SCOPE, profile).unwrap();
    assert_eq!(out.reservation_roster(SCOPE, profile), Some(original));

    out.delivery_failed(owner, endpoint).unwrap();
    assert_eq!(out.reservation_roster(SCOPE, profile), None);
    let replacement = out.rejoin_rtp(owner, endpoint, SCOPE, profile).unwrap();
    assert_ne!(replacement, endpoint);
    assert_eq!(out.head(), START);
    assert_eq!(out.reservation_roster(SCOPE, profile), None);

    out.reset_receivers(owner).unwrap();
    assert_eq!(out.head(), START);
    let fresh = out.reservation_roster(SCOPE, profile).unwrap();
    assert_ne!(fresh, original);
}

/// Left sample of a ramp frame; right is its negation. Stays far below clipping.
pub(super) fn ramp(frame: u64) -> i16 {
    (frame % 8192) as i16
}

pub(super) fn sealed_ramp(frames: u32) -> SealedLocalWave {
    let bytes = frames * 4;
    let mut wav = File::from(
        memfd_create(
            "synthetic-seek-successor",
            MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
        )
        .unwrap(),
    );
    let mut data = Vec::with_capacity(bytes as usize + 44);
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(bytes + 36).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    data.extend_from_slice(&48_000_u32.to_le_bytes());
    data.extend_from_slice(&192_000_u32.to_le_bytes());
    data.extend_from_slice(b"\x04\0\x10\0data");
    data.extend_from_slice(&bytes.to_le_bytes());
    for frame in 0..frames {
        let left = ramp(frame.into());
        data.extend_from_slice(&left.to_le_bytes());
        data.extend_from_slice(&(-left).to_le_bytes());
    }
    wav.write_all(&data).unwrap();
    fcntl(
        &wav,
        FcntlArg::F_ADD_SEALS(
            SealFlag::F_SEAL_WRITE | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_SHRINK,
        ),
    )
    .unwrap();
    let read = File::open(format!("/proc/self/fd/{}", wav.as_raw_fd())).unwrap();
    SealedLocalWave::from_file(read, u64::from(bytes + 44).try_into().unwrap()).unwrap()
}

#[test]
fn seek_stop_releases_mapping_for_real_same_graph_successor() {
    const SEEK: u64 = 80;
    let wav = sealed_ramp(192);
    let (mut clock, admission) = clock(NOMINAL);
    let profile = Profile::l16(&[0, 1]).unwrap();
    let owner = target(&mut clock, &admission, profile);
    let (control, mut render) = graph();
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
                COMPILED.content_frame,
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
                    || Some(at + PERIOD),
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
    assert_eq!(render.effective_anchor(binding), Some(COMPILED));

    // A fresh output at the compiled start, not a rewind of the retired output.
    // No graph submission or activation replaces the binding after the seek.
    let mut next = output(profile);
    let next_fence = HandoffFence::default();
    let mut next_prefix = [0.; SAMPLES];
    let mut next_sample = None;
    // The original programme-frame window still admits this independent
    // synthetic successor; never rewind the monotonic clock or reuse SSRC.
    let next_at = at + PERIOD;
    let ready = owner
        .reserve(
            wav.wave(),
            &next,
            COMPILED.content_frame,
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
