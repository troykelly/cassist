use super::*;
use crate::file_source::Error as WaveError;
use crate::{
    aes67_sdp::{Origin, Transmit},
    broadcast_clock::{
        self as bc,
        ptp::{
            window::{packet_window, Budget},
            Admission, Capture, Servo, Source,
        },
        BroadcastClock,
    },
    fanout::{Profile, Scope},
    graph::{processing_graph, Change, NodeId, NodeKind, ProcessingControl, ProcessingRender},
    processing::{Anchor, Domain, Format, Operation, Permission, Spec},
    rtp::{Aes67Pcm, Encoding, Packet},
    session::reservation::StreamPoll,
};
use crate::{
    lan::{AccessList, LanAuthority},
    session::{output::OutputLimits, Limits},
    Config,
};
use std::{
    cell::Cell,
    num::{NonZeroU32, NonZeroUsize},
    time::Duration,
};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::atomic::AtomicUsize,
};
static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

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

    fn open(&self) -> Result<LocalWave, WaveError> {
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
const START: u64 = 7680;
const NOW: u64 = 100_000_100;
const BUDGET: Budget = Budget {
    min_lead_ns: 1_000_000,
    max_lead_ns: 58_000_000,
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

fn clock_source() -> Source {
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
fn fixture() -> (
    BroadcastClock,
    Admission,
    Owner,
    ProcessingControl,
    ProcessingRender,
) {
    let source = clock_source();
    let mut clock = BroadcastClock::new(bc::Config {
        sample_rate: 48000.try_into().unwrap(),
        min_spacing_ns: 1_000_000.try_into().unwrap(),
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

/// An exact observation of the fixture clock: 48 frames per millisecond.
fn capture_at(epoch: bc::Epoch, at: u64) -> Capture {
    Capture {
        epoch,
        source: clock_source(),
        servo: Servo::LockedFollower,
        ptp_timescale: true,
        time_traceable: true,
        frequency_traceable: true,
        hardware_timestamping: true,
        before_ns: at,
        after_ns: at + 100,
        frame: at / 1_000_000 * 48,
        phc_tai_ns: 1_000_000_000 + at,
        offset_ns: -50,
        clock_error_ns: 100.try_into().unwrap(),
        latch_error_ns: 50.try_into().unwrap(),
    }
}

#[cfg(target_os = "linux")]
fn kernel_ns() -> u64 {
    bc::ptp::linux::sample::monotonic_ns().unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Forecast {
    Good,
    LostReceipt,
    ClockLost,
    OwnerDropped,
    EndOfFile,
    Replaced,
    Stale,
    Cancel,
    Revoke,
    Expired,
    BeforeCompletion,
    GraphDenied,
    SourceDenied,
    TargetDenied,
    BindingChanged,
    Worker,
    WorkerStalled,
    WorkerClockLoss,
    WorkerExpiry,
    WorkerExpiryOnWake,
    WorkerLate,
    WorkerRevokedBeforeStart,
    WorkerEarlyAlarm,
    WorkerRepeatedEarlyAlarm,
    MonotonicLostAtSend,
}

/// How the worker fixture waits. Only `Event` is deterministic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Timing {
    Event,
    TokioTimer,
    /// The production alarm, for this many 1 ms packets.
    #[cfg(target_os = "linux")]
    KernelTimer(usize),
}

/// The production schedule, moved by a constant into the fixture's synthetic
/// time. Both count CLOCK_MONOTONIC nanoseconds at the same rate.
#[cfg(target_os = "linux")]
struct KernelClock {
    inner: worker::Monotonic,
    base: u64,
    lateness: std::cell::RefCell<Vec<u64>>,
}

#[cfg(target_os = "linux")]
impl worker::Schedule for KernelClock {
    type Alarm = u64;

    fn open(&self) -> io::Result<()> {
        self.inner.open()
    }

    fn now(&self) -> Option<u64> {
        self.inner.now()?.checked_sub(self.base)
    }

    fn sample(&self) -> Option<(Instant, u64, u64)> {
        let (at, lower, upper) = self.inner.sample()?;
        Some((
            at,
            lower.checked_sub(self.base)?,
            upper.checked_sub(self.base)?,
        ))
    }

    fn at(&self, value: u64) -> Option<u64> {
        self.inner.at(value.checked_add(self.base)?)
    }

    async fn wait<'a>(
        &self,
        fence: &crate::session::reservation::HandoffFence,
        captures: &mut worker::ClockInbox,
        decoded: &mut tokio::sync::mpsc::Receiver<reservation::Decoded<'a>>,
        alarm: u64,
    ) -> worker::Wake<'a> {
        let ahead = self.inner.now().is_some_and(|now| now < alarm);
        let wake = self.inner.wait(fence, captures, decoded, alarm).await;
        if ahead && matches!(wake, worker::Wake::Alarm) {
            if let Some(now) = self.inner.now() {
                self.lateness.borrow_mut().push(now.saturating_sub(alarm));
            }
        }
        wake
    }
}

#[cfg(target_os = "linux")]
fn print_percentiles(name: &str, samples: &mut [u64]) {
    samples.sort_unstable();
    let Some(last) = samples.len().checked_sub(1) else {
        println!("{name}: no samples");
        return;
    };
    let at = |per_mille: usize| samples[last * per_mille / 1000];
    println!(
        "{name} ns: n={} p50={} p90={} p99={} p99.9={} max={}",
        samples.len(),
        at(500),
        at(900),
        at(990),
        at(999),
        samples[last]
    );
}

fn run(fault: Forecast) {
    run_with_timing(fault, Timing::Event);
}

fn run_with_timing(fault: Forecast, timing: Timing) {
    assert!(timing == Timing::Event || matches!(fault, Forecast::Worker));
    #[cfg(target_os = "linux")]
    let packets = match timing {
        Timing::KernelTimer(packets) => packets,
        _ => 3,
    };
    #[cfg(not(target_os = "linux"))]
    let packets = 3;
    let accepted = matches!(
        fault,
        Forecast::Good
            | Forecast::LostReceipt
            | Forecast::OwnerDropped
            | Forecast::EndOfFile
            | Forecast::Worker
            | Forecast::WorkerStalled
            | Forecast::WorkerClockLoss
            | Forecast::WorkerExpiry
            | Forecast::WorkerExpiryOnWake
            | Forecast::WorkerLate
            | Forecast::WorkerRevokedBeforeStart
            | Forecast::WorkerEarlyAlarm
            | Forecast::WorkerRepeatedEarlyAlarm
            | Forecast::MonotonicLostAtSend
    );
    // One skipped frame, the whole packets, then a two-frame tail.
    let raw: Vec<i16> = (0..2 * (48 * packets + 3))
        .map(|i| (i as i32 - 147) as i16)
        .collect();
    let wave = Fixture::new(&wave(2, &raw)).open().unwrap();
    let (mut clock, ptp, owner, control, mut render) = fixture();
    let win = packet_window(&mut clock, ptp.epoch(), NOW, START, BUDGET).unwrap();
    let g = 1.try_into().unwrap();
    let generations = Generations {
        source: g,
        target: g,
        graph: g,
        roster: g,
        route: g,
        clock: g,
    };
    let names = ["source", "target", "graph"];
    let registered = Registered::new(names, &wave, &owner, (SOURCE, TAP), generations).unwrap();
    let replacement = Registered::new(
        names,
        &wave,
        &owner,
        (SOURCE, TAP),
        Generations {
            route: 2.try_into().unwrap(),
            ..generations
        },
    )
    .unwrap();
    let binding = Binding {
        instance: [1; 16],
        socket: [2; 16],
    };
    let now = ClockSample::at(Instant::now(), 1_800_000_000);
    let deadline = now.monotonic + Duration::from_millis(20);
    let mut authority = LanAuthority::start(now).unwrap();
    let graphs: &[&str] = if matches!(fault, Forecast::GraphDenied) {
        &[]
    } else {
        &["graph"]
    };
    let sources: &[&str] = if matches!(fault, Forecast::SourceDenied) {
        &[]
    } else {
        &["source"]
    };
    let targets: &[&str] = if matches!(fault, Forecast::TargetDenied) {
        &[]
    } else {
        &["target"]
    };
    let acl = AccessList::new(targets, sources, graphs, &[]).unwrap();
    let grant = authority
        .issue(now, crate::lan::Permission::Control, acl)
        .unwrap();
    let pair = authority
        .redeem(
            now,
            &grant.secret,
            &Secret::parse(&URL_SAFE_NO_PAD.encode([8; 32])).unwrap(),
        )
        .unwrap();
    let mut sessions = Sessions::new(
        SessionCatalog::new(&["target"], &["source"]).unwrap(),
        binding.instance,
    )
    .unwrap();
    let id = sessions
        .control
        .create(0, SessionAuthority::new(pair.controller_id), now.monotonic)
        .unwrap()
        .id
        .clone();
    let s = sessions
        .control
        .edit(
            0,
            Edit::Enqueue {
                source: sessions.catalog.source("source").unwrap(),
                before: None,
            },
            now.monotonic,
        )
        .unwrap();
    let entry = s.queue[0].id.clone();
    let user = authority.authenticate(now, &pair.access_token).unwrap();
    let revision = tag(
        &id,
        pair.controller_id,
        s.revision,
        user.binding_revision(),
        true,
    );
    let key = "00000000-0000-4000-8000-000000000001";
    let request = || super::Capture {
        binding,
        session: &id,
        entry: &entry,
        if_match: &revision,
        generations,
        now: now.monotonic,
        deadline,
    };
    let captured = transaction::begin(&registered, &mut sessions, &user, request(), key);
    if matches!(
        fault,
        Forecast::GraphDenied | Forecast::SourceDenied | Forecast::TargetDenied
    ) {
        assert!(matches!(captured, Err(Problem::NotFound)));
        return;
    }
    let (pending, selected, cancel) = captured.unwrap();
    let dirty = sessions
        .watches
        .track_detail_for_fixture(&id, pair.controller_id);
    assert!(!dirty());
    assert!(matches!(
        transaction::begin(&registered, &mut sessions, &user, request(), key),
        Err(Problem::IdempotencyConflict)
    ));
    let mut output = session_output_at(48, START);
    let aborted = AtomicBool::new(false);
    let fence = pending.fence();
    let mut scratch = [0.; 96];
    let sends = Cell::new(0usize);
    #[cfg(target_os = "linux")]
    let sent_at = std::cell::RefCell::new(Vec::with_capacity(packets));
    let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_nonblocking(true).unwrap();
    let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.set_nonblocking(true).unwrap();
    tx.connect(rx.local_addr().unwrap()).unwrap();
    // Catch-up spacing only; on-time packets follow their 1 ms windows.
    let gap: u64 = 500_000;
    let mut staged = selected
        .stage(
            Preflight {
                output: &mut output,
                control: &control,
                render: &mut render,
                clock: &mut clock,
                scratch: &mut scratch,
                frame: 1,
                cancelled: &aborted,
                stream: StreamStart {
                    fence: &fence,
                    budget: BUDGET,
                    min_gap_ns: gap.try_into().unwrap(),
                    ssrc: 7,
                    sequence: 65534,
                },
            },
            || Some((now.monotonic, NOW, NOW)),
            || Some(NOW),
            || {
                if matches!(fault, Forecast::BeforeCompletion) {
                    now.monotonic + Duration::from_nanos(1)
                } else {
                    now.monotonic
                }
            },
            |data| {
                let i = sends.get();
                assert!(i < packets);
                let mut bytes = [0; 204];
                bytes[..12].copy_from_slice(data.header());
                bytes[12..].copy_from_slice(data.payload());
                let packet = Packet::parse(&bytes).unwrap();
                assert_eq!(packet.sequence, 65534u16.wrapping_add(i as u16));
                assert_eq!(packet.timestamp, 48_000 + START as u32 + 17 + 48 * i as u32);
                let expected = raw[2 + 96 * i..2 + 96 * (i + 1)]
                    .iter()
                    .flat_map(|s| s.to_be_bytes());
                assert!(packet.payload.iter().copied().eq(expected));
                if tx.send(&bytes)? != bytes.len() {
                    return Err(io::Error::other("incomplete UDP"));
                }
                #[cfg(target_os = "linux")]
                if packets > 3 {
                    sent_at.borrow_mut().push(kernel_ns());
                }
                sends.set(i + 1);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(sends.get(), 0);
    assert!(!dirty());
    if matches!(fault, Forecast::ClockLost) {
        clock.suspend(ptp.epoch(), NOW).unwrap();
    }
    if matches!(fault, Forecast::Stale) {
        sessions
            .control
            .edit(
                0,
                Edit::Enqueue {
                    source: sessions.catalog.source("source").unwrap(),
                    before: None,
                },
                now.monotonic,
            )
            .unwrap();
    }
    if matches!(fault, Forecast::Revoke) {
        assert!(authority.revoke_controller(now, pair.controller_id));
    }
    if matches!(fault, Forecast::Cancel) {
        assert!(cancel.cancel());
    }
    let live = if matches!(fault, Forecast::Replaced) {
        &replacement
    } else {
        &registered
    };
    let authority = std::sync::Mutex::new(authority);
    let sessions = std::sync::Mutex::new(sessions);
    let result = {
        let mut guard = authority.lock().unwrap();
        guard
            .authenticate(now, &pair.access_token)
            .map_err(Problem::from)
            .and_then(|user| {
                let mut sessions = sessions.try_lock().map_err(|_| Problem::RateLimited)?;
                let current = if matches!(fault, Forecast::BindingChanged) {
                    Binding {
                        socket: [3; 16],
                        ..binding
                    }
                } else {
                    binding
                };
                pending.commit(
                    &mut staged,
                    live,
                    &mut sessions,
                    &user,
                    current,
                    &mut clock,
                    (
                        if matches!(fault, Forecast::Expired) {
                            deadline
                        } else {
                            now.monotonic
                        },
                        NOW,
                    ),
                )
            })
    };
    let mut sessions = sessions.into_inner().unwrap();
    assert_eq!(sends.get(), 0);
    assert_eq!(dirty(), accepted, "{fault:?}");
    assert_eq!(sessions.receipts.len(), 1);
    assert_eq!(
        sessions.control.sessions[0].revision,
        if matches!(fault, Forecast::Stale) || accepted {
            2
        } else {
            1
        }
    );
    if !accepted {
        assert!(
            match fault {
                Forecast::Revoke | Forecast::BindingChanged =>
                    matches!(result, Err(Problem::Unauthenticated)),
                Forecast::Stale => matches!(result, Err(Problem::StaleRevision)),
                Forecast::Cancel
                | Forecast::Expired
                | Forecast::BeforeCompletion
                | Forecast::ClockLost => matches!(result, Err(Problem::Unavailable)),
                Forecast::Replaced => matches!(result, Err(Problem::InvalidState)),
                _ => false,
            },
            "{fault:?}"
        );
        assert!(matches!(sessions.receipts[0].kind, Committed::Rejected));
        drop(result);
        drop(staged);
        assert!(output.checkpoint().is_none());
        return;
    }
    let (mut published, release) = result.unwrap();
    let session = &sessions.control.sessions[0];
    assert_eq!(session.changes.back().unwrap().0, 2);
    let status = Sessions::status_projection(session, "test");
    assert_eq!(status["commandedState"], "playing");
    assert_eq!(status["activeEntryId"], entry);
    assert_eq!(status["contentGeneration"], "g2");
    assert_eq!(status["presentation"]["state"], "unknown");
    assert!(matches!(
        sessions
            .control
            .edit(0, Edit::Remove { entry: &entry }, now.monotonic),
        Err(core::Error::InvalidState)
    ));
    let mut authority = authority.into_inner().unwrap();
    let user = authority.authenticate(now, &pair.access_token).unwrap();
    let pre = Preconditions {
        instance: None,
        revision: Some(revision.clone()),
        key: Some(key.to_owned()),
    };
    assert!(matches!(
        sessions.write(
            &Request {
                user: &user,
                controller: pair.controller_id,
                instance: "unused",
                now: now.monotonic,
                pre: &pre,
                app: None
            },
            super::Write::Edit(
                &id,
                &Command::Remove {
                    entry_id: entry.clone()
                }
            )
        ),
        Err(Problem::IdempotencyConflict)
    ));
    if matches!(fault, Forecast::LostReceipt) {
        let replacement_socket = Binding {
            socket: [3; 16],
            ..binding
        };
        assert!(matches!(
            release.receipt(
                &registered,
                &sessions,
                &user,
                replacement_socket,
                now.monotonic
            ),
            Err(Problem::Unauthenticated)
        ));
    } else {
        assert_eq!(
            release
                .receipt(&registered, &sessions, &user, binding, now.monotonic)
                .unwrap()
                .revision,
            2
        );
    }
    assert!(matches!(
        transaction::begin(&registered, &mut sessions, &user, request(), key),
        Err(Problem::IdempotencyConflict)
    ));
    assert!(!cancel.cancel());
    if matches!(
        fault,
        Forecast::Worker
            | Forecast::WorkerStalled
            | Forecast::WorkerClockLoss
            | Forecast::WorkerExpiry
            | Forecast::WorkerExpiryOnWake
            | Forecast::WorkerLate
            | Forecast::WorkerRevokedBeforeStart
            | Forecast::WorkerEarlyAlarm
            | Forecast::WorkerRepeatedEarlyAlarm
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let decoded_count = std::sync::atomic::AtomicUsize::new(0);
        let (sender, mut captures) = worker::clock_slot(&fence);
        let (entered, loaned) = std::sync::mpsc::sync_channel(1);
        let (release_loan, release) = std::sync::mpsc::sync_channel(1);
        let held = matches!(fault, Forecast::WorkerStalled | Forecast::WorkerClockLoss);
        if matches!(fault, Forecast::WorkerRevokedBeforeStart) {
            fence.revoke();
        }
        // The fixture's last observation is at 100 ms and is valid for 200 ms.
        const EXPIRY: u64 = 300_000_001;
        // Drive a chosen synthetic event schedule, independent of host timer
        // resolution and decoder thread scheduling; the UDP socket stays real.
        let origin_ns = match fault {
            Forecast::Worker | Forecast::WorkerEarlyAlarm | Forecast::WorkerRepeatedEarlyAlarm => {
                101_000_100
            }
            Forecast::WorkerLate => 160_000_000,
            Forecast::WorkerExpiry => EXPIRY,
            _ => NOW,
        };
        let anchor = worker::FixtureSchedule::new(origin_ns).with_early_alarms(match fault {
            Forecast::WorkerEarlyAlarm => 1,
            Forecast::WorkerRepeatedEarlyAlarm => 2,
            _ => 0,
        });
        // Every packet window here closes before expiry, so only a late wake
        // can carry a running worker from a valid observation to an expired one.
        let anchor = if matches!(fault, Forecast::WorkerExpiryOnWake) {
            anchor.with_late_wake(EXPIRY)
        } else {
            anchor
        };
        let epoch = ptp.epoch();
        if matches!(
            fault,
            Forecast::Worker | Forecast::WorkerEarlyAlarm | Forecast::WorkerRepeatedEarlyAlarm
        ) {
            // The capture is already available at this synthetic start time.
            // Never race a sleeping producer against the worker's deadline.
            assert!(sender.submit(capture_at(epoch, 101_000_000)));
        }
        #[cfg(target_os = "linux")]
        if let Timing::KernelTimer(_) = timing {
            let base = kernel_ns() - origin_ns;
            let schedule = KernelClock {
                inner: worker::Monotonic::new(),
                base,
                lateness: Vec::with_capacity(2 * packets).into(),
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rx.set_nonblocking(false).unwrap();
            rx.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            let received = AtomicUsize::new(0);
            let (end, cost) = std::thread::scope(|scope| {
                // Fresh exact captures, as a live collector would supply them.
                scope.spawn(move || {
                    for at in (120_000_000..).step_by(20_000_000) {
                        while let Some(left) = (base + at + 100).checked_sub(kernel_ns()) {
                            std::thread::sleep(Duration::from_nanos(left.max(1)));
                        }
                        if !sender.submit(capture_at(epoch, at)) {
                            return;
                        }
                    }
                });
                // Ends on the first quiet interval, after the stream does.
                scope.spawn(|| {
                    while rx.recv(&mut [0; 205]).is_ok() {
                        received.fetch_add(1, Ordering::Relaxed);
                    }
                });
                worker::run(published, &mut clock, &ptp, &schedule, captures, &runtime)
            });
            // `win` opens at the first packet; each later one opens 1 ms on.
            let opens = base + win.earliest_ns();
            let mut late: Vec<u64> = sent_at
                .borrow()
                .iter()
                .enumerate()
                .map(|(i, at)| at.saturating_sub(opens + 1_000_000 * i as u64))
                .collect();
            println!(
                "{end:?}, {cost:?}, received {}",
                received.load(Ordering::Relaxed)
            );
            print_percentiles("alarm lateness", &mut schedule.lateness.borrow_mut());
            print_percentiles("send after window opens", &mut late);
            // Completion, not lateness: a slow alarm ends the stream early.
            assert!(matches!(end, worker::End::Finished), "{end:?}, {cost:?}");
            assert_eq!(cost.packets, packets as u64);
            return;
        }
        let (end, cost) = std::thread::scope(|scope| {
            let t = &fence;
            let count = &decoded_count;
            let target_owner = &owner;
            scope.spawn(move || {
                match fault {
                    Forecast::WorkerClockLoss => {
                        // Lose the collector during the first real scoped
                        // loan, before advancing the synthetic packet alarm.
                        loaned.recv_timeout(Duration::from_secs(5)).unwrap();
                        drop(sender);
                        assert!(t.is_drained());
                        release_loan.send(()).unwrap();
                        return;
                    }
                    Forecast::WorkerStalled => {
                        loaned.recv_timeout(Duration::from_secs(5)).unwrap();
                        t.revoke();
                        // Retire while decoder still owns its exact loan.
                        // Wait for owner-stop cancellation, not the one
                        // owning worker's terminal drain notification.
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_time()
                            .build()
                            .unwrap();
                        rt.block_on(async {
                            tokio::time::timeout(Duration::from_secs(5), sender.owner_closed())
                                .await
                                .unwrap();
                        });
                        assert!(t.is_drained());
                        assert!(target_owner.reserved_in_fixture());
                        release_loan.send(()).unwrap();
                        return;
                    }
                    _ => {}
                }
                // Keep the clock sender open until the actual worker closes.
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(5), sender.owner_closed())
                        .await
                        .unwrap();
                });
                drop(sender);
            });
            let outcome = if held {
                worker::run_with_decoder(
                    &mut published,
                    &mut clock,
                    &ptp,
                    &anchor,
                    &mut captures,
                    &runtime,
                    move |job| {
                        entered.send(()).unwrap();
                        release.recv_timeout(Duration::from_secs(5)).unwrap();
                        assert!(t.is_drained());
                        count.fetch_add(1, Ordering::Relaxed);
                        job.decode()
                    },
                )
            } else if timing == Timing::TokioTimer {
                let anchor = worker::ProbeSchedule::new(Instant::now(), origin_ns);
                worker::run(published, &mut clock, &ptp, &anchor, captures, &runtime)
            } else {
                worker::run(published, &mut clock, &ptp, &anchor, captures, &runtime)
            };
            outcome
        });
        match fault {
            Forecast::Worker | Forecast::WorkerEarlyAlarm => {
                assert!(matches!(end, worker::End::Finished), "{end:?}, {cost:?}");
                assert_eq!(cost.packets, 3);
                assert_eq!(cost.captures, 1);
            }
            Forecast::WorkerClockLoss => {
                assert!(matches!(
                    end,
                    worker::End::Retired | worker::End::CollectorLost
                ));
                assert_eq!((cost.decode_loans, cost.packets, cost.captures), (1, 0, 0));
            }
            Forecast::WorkerStalled => assert!(
                decoded_count.load(Ordering::Relaxed) == 1
                    && cost.decode_loans == 1
                    && matches!(end, worker::End::Retired),
                "{end:?}, {cost:?}"
            ),
            Forecast::WorkerExpiry => {
                assert!(
                    matches!(end, worker::End::ClockExpired),
                    "{end:?}, {cost:?}"
                );
                assert_eq!((cost.polls, cost.packets, cost.captures), (0, 0, 0));
                // Already expired: end before any loan or wait, not after one.
                assert_eq!((cost.decode_loans, cost.timer_wakes), (0, 0));
            }
            Forecast::WorkerExpiryOnWake => {
                // The clock's own expiry would end as a stream timing error.
                assert!(
                    matches!(end, worker::End::ClockExpired),
                    "{end:?}, {cost:?}"
                );
                assert!(cost.polls > 0 && cost.timer_wakes > 0, "{cost:?}");
                assert_eq!((cost.packets, cost.captures), (0, 0));
            }
            Forecast::WorkerLate => {
                assert!(
                    matches!(
                        end,
                        worker::End::Stream(crate::session::reservation::StreamError::Timing(
                            bc::ptp::window::Error::Late
                        ))
                    ),
                    "{end:?}, {cost:?}"
                );
                assert_eq!(cost.packets, 0);
            }
            Forecast::WorkerRevokedBeforeStart => assert!(matches!(end, worker::End::Retired)),
            Forecast::WorkerRepeatedEarlyAlarm => {
                assert!(matches!(end, worker::End::InvalidAlarm), "{end:?}");
                assert_eq!(cost.packets, 0);
            }
            _ => unreachable!(),
        }
        assert!(cost.polls < 20, "{cost:?}");
        let mut received = 0;
        // One extra byte detects oversized datagrams even when recv truncates.
        let mut buffer = [0u8; 205];
        loop {
            let n = match rx.recv(&mut buffer) {
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("synthetic UDP receive: {err}"),
            };
            assert_eq!(n, 204);
            assert!(received < 3);
            let p = Packet::parse(&buffer[..n]).unwrap();
            assert_eq!(p.sequence, 65534u16.wrapping_add(received as u16));
            assert_eq!(
                p.timestamp,
                48_000 + START as u32 + 17 + 48 * received as u32
            );
            let expected = raw[2 + 96 * received..2 + 96 * (received + 1)]
                .iter()
                .flat_map(|s| s.to_be_bytes());
            assert!(p.payload.iter().copied().eq(expected));
            received += 1;
        }
        assert_eq!(received, sends.get());
        assert_eq!(received as u64, cost.packets);
        assert!(fence.is_drained());
        assert!(!owner.reserved_in_fixture());
        transaction::reconcile(&mut sessions, now.monotonic);
        assert_eq!(sessions.control.sessions[0].revision, 3);
        return;
    }
    if matches!(fault, Forecast::MonotonicLostAtSend) {
        let reads = Cell::new(0);
        let at = win.earliest_ns();
        assert!(matches!(
            published.stream.poll_checked(&mut clock, || {
                let read = reads.get();
                reads.set(read + 1);
                (read < 3).then_some(at)
            }),
            Err(crate::session::reservation::StreamError::MonotonicLost)
        ));
        assert_eq!(reads.get(), 4);
        assert_eq!(sends.get(), 0);
        assert_eq!(
            rx.recv(&mut [0u8; 205]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(published);
        drop(staged);
        assert!(fence.is_drained());
        assert!(output.checkpoint().is_none());
        return;
    }
    assert_eq!(
        published.stream.poll(&mut clock, || NOW).unwrap(),
        StreamPoll::WaitUntil(win.earliest_ns())
    );
    for i in 0..3 {
        if i != 1 {
            let job = published.stream.request_decode().unwrap().unwrap();
            let completed =
                std::thread::scope(|scope| scope.spawn(|| job.decode()).join().unwrap());
            published.stream.receive(completed).unwrap();
        }
        let at = win.earliest_ns() + i * 1_000_000;
        if i > 0 {
            assert_eq!(
                published.stream.poll(&mut clock, || at - 1).unwrap(),
                StreamPoll::WaitUntil(at)
            );
        }
        assert_eq!(
            published.stream.poll(&mut clock, || at).unwrap(),
            StreamPoll::Sent
        );
    }
    match fault {
        Forecast::OwnerDropped => assert!(!fence.revoked()),
        Forecast::EndOfFile => {
            let job = published.stream.request_decode().unwrap().unwrap();
            published.stream.receive(job.decode()).unwrap();
            assert_eq!(
                published
                    .stream
                    .poll(&mut clock, || win.earliest_ns() + 3 * 1_000_000)
                    .unwrap(),
                StreamPoll::Finished {
                    discarded_tail_frames: 2
                }
            );
        }
        _ => {
            assert!(transaction::terminal(
                &mut sessions,
                &id,
                2,
                &fence,
                now.monotonic,
                true
            ));
            assert!(published
                .stream
                .poll(&mut clock, || win.earliest_ns() + 3 * 1_000_000)
                .is_err());
        }
    }
    assert_eq!(sends.get(), 3);
    drop(published);
    drop(staged);
    assert!(output.checkpoint().is_none());
    transaction::reconcile(&mut sessions, now.monotonic);
    assert!(!transaction::terminal(
        &mut sessions,
        &id,
        2,
        &fence,
        now.monotonic,
        true
    ));
    assert_eq!(sessions.control.sessions[0].revision, 3);
    assert!(matches!(sessions.receipts[0].kind, Committed::Started(2)));
}

#[test]
fn event_worker_uses_real_nonblocking_udp_and_drains() {
    // Deterministic deadline choices are not OS scheduling evidence. The real
    // timer/select contract has its own idle-wait test; the ignored cost probe
    // below still exercises real elapsed time end to end, with no retry.
    for case in [
        Composed::Finish,
        Composed::RevokeCredential,
        Composed::RetireRoute,
        Composed::ExpireResource,
    ] {
        composed_service_worker(case);
    }
    for fault in [
        Forecast::WorkerStalled,
        Forecast::WorkerClockLoss,
        Forecast::WorkerExpiry,
        Forecast::WorkerExpiryOnWake,
        Forecast::WorkerLate,
        Forecast::WorkerRevokedBeforeStart,
        Forecast::WorkerEarlyAlarm,
        Forecast::WorkerRepeatedEarlyAlarm,
        Forecast::MonotonicLostAtSend,
    ] {
        run(fault);
    }
}

#[derive(Debug)]
enum Composed {
    Finish,
    RevokeCredential,
    RetireRoute,
    ExpireResource,
    #[cfg(target_os = "linux")]
    Seek(SeekCase),
    #[cfg(target_os = "linux")]
    Url(UrlCase),
}

#[cfg(target_os = "linux")]
#[path = "url_tests.rs"]
mod url_tests;
#[cfg(target_os = "linux")]
use url_tests::UrlCase;

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SeekCase {
    Accept,
    Backward,
    Stale,
    Revoke,
    ExpireAtApply,
    LoseClockAtApply,
    LoseClockAfterDenial,
    Contended,
    AuthorityBusy,
    AuthorityClockUnavailable,
}

#[cfg(target_os = "linux")]
fn sealed_seek_wave(bytes: &[u8]) -> crate::file_source::SealedLocalWave {
    use nix::{
        fcntl::{fcntl, FcntlArg, SealFlag},
        sys::memfd::{memfd_create, MFdFlags},
    };
    use std::{num::NonZeroU64, os::fd::AsRawFd};

    let mut file = File::from(
        memfd_create(
            "synthetic-owner-seek",
            MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
        )
        .unwrap(),
    );
    file.write_all(bytes).unwrap();
    fcntl(
        &file,
        FcntlArg::F_ADD_SEALS(
            SealFlag::F_SEAL_WRITE | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_SHRINK,
        ),
    )
    .unwrap();
    let reader = File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
    crate::file_source::SealedLocalWave::from_file(
        reader,
        NonZeroU64::new(bytes.len().try_into().unwrap()).unwrap(),
    )
    .unwrap()
}

#[cfg(target_os = "linux")]
struct ObserveSeek<'a, F, P> {
    inner: worker::FixtureSchedule,
    observe: F,
    revoke: P,
    case: SeekCase,
    deadline: Instant,
    publish: Cell<u32>,
    apply: Cell<u32>,
    expired: Cell<bool>,
    lost: Cell<bool>,
    authority: &'a std::sync::Mutex<LanAuthority>,
    held_authority: std::cell::RefCell<Option<std::sync::MutexGuard<'a, LanAuthority>>>,
    prepared: Cell<u32>,
    staged: Cell<u32>,
}

#[cfg(target_os = "linux")]
impl<F: Fn(), P: Fn()> worker::Schedule for ObserveSeek<'_, F, P> {
    type Alarm = u64;

    fn now(&self) -> Option<u64> {
        if self.lost.get() {
            None
        } else {
            self.inner.now()
        }
    }

    fn sample(&self) -> Option<(Instant, u64, u64)> {
        self.inner.sample()
    }

    fn at(&self, value: u64) -> Option<u64> {
        self.inner.at(value)
    }

    fn loaned(&self) {
        self.inner.loaned();
    }

    fn completed(&self) {
        self.inner.completed();
    }

    fn seek_wait_ready(&self) -> bool {
        self.inner.seek_wait_ready()
    }

    fn seek_prepared(&self, result: Result<(), &Problem>) {
        self.prepared.set(self.prepared.get() + 1);
        if self.case == SeekCase::Stale {
            assert!(
                matches!(result, Err(Problem::StaleRevision)),
                "{:?}: {result:?}",
                self.case
            );
        } else {
            assert!(
                result.is_ok(),
                "{:?}: seek preparation {result:?}",
                self.case
            );
        }
    }

    fn seek_staged(&self, ready: bool) {
        self.staged.set(self.staged.get() + 1);
        assert!(
            ready && self.case != SeekCase::Stale,
            "{:?}: seek staged {ready}",
            self.case
        );
    }

    fn before_seek_publish(&self) {
        self.publish.set(self.publish.get() + 1);
        if matches!(self.case, SeekCase::Revoke | SeekCase::LoseClockAfterDenial) {
            (self.revoke)();
        }
        if self.case == SeekCase::LoseClockAfterDenial {
            self.lost.set(true);
        }
        if self.case == SeekCase::AuthorityBusy {
            assert!(self
                .held_authority
                .borrow_mut()
                .replace(self.authority.lock().unwrap())
                .is_none());
        }
    }

    fn after_seek_publish(&self, result: &Result<u64, Problem>) {
        let held = self.held_authority.borrow_mut().take();
        let was_held = held.is_some();
        drop(held);
        assert_eq!(was_held, self.case == SeekCase::AuthorityBusy);
        if was_held {
            assert!(matches!(result, Err(Problem::RateLimited)), "{result:?}");
        }
    }

    fn before_seek_apply(&self) {
        self.apply.set(self.apply.get() + 1);
        if self.case == SeekCase::LoseClockAtApply {
            self.lost.set(true);
        }
        if self.case == SeekCase::ExpireAtApply {
            self.expired.set(true);
        }
    }

    fn seek_now(&self) -> Instant {
        if self.expired.get() {
            self.deadline
        } else {
            Instant::now()
        }
    }

    fn hold_seek_publication(&self) -> bool {
        self.case == SeekCase::Contended
    }

    fn seek_authority_sample(&self) -> Result<ClockSample, crate::lan::PairingError> {
        match self.case {
            SeekCase::AuthorityClockUnavailable => Err(crate::lan::PairingError::Unavailable),
            _ => ClockSample::now(),
        }
    }

    async fn wait<'a>(
        &self,
        fence: &crate::session::reservation::HandoffFence,
        captures: &mut worker::ClockInbox,
        decoded: &mut tokio::sync::mpsc::Receiver<reservation::Decoded<'a>>,
        alarm: u64,
    ) -> worker::Wake<'a> {
        (self.observe)();
        self.inner.wait(fence, captures, decoded, alarm).await
    }
}

#[cfg(target_os = "linux")]
#[test]
fn sealed_owner_seek_keeps_rtp_timeline_and_updates_only_current_mapping() {
    composed_service_worker(Composed::Seek(SeekCase::Accept));
    composed_service_worker(Composed::Seek(SeekCase::Backward));
    composed_service_worker(Composed::Seek(SeekCase::Stale));
}

#[cfg(target_os = "linux")]
#[test]
fn sealed_owner_seek_fences_staged_publication_and_fallback() {
    for case in [
        SeekCase::Revoke,
        SeekCase::ExpireAtApply,
        SeekCase::LoseClockAtApply,
        SeekCase::LoseClockAfterDenial,
        SeekCase::Contended,
        SeekCase::AuthorityBusy,
        SeekCase::AuthorityClockUnavailable,
    ] {
        composed_service_worker(Composed::Seek(case));
    }
}

fn composed_service_worker(case: Composed) {
    use crate::lan_service::{ws, LocalService};
    use crate::session::reservation::HandoffFence;
    use composition::{Output, Request, ResourceLease, Route, Sink, StartError};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use std::net::{TcpListener, UdpSocket};

    #[cfg(target_os = "linux")]
    let url_case = match case {
        Composed::Url(case) => Some(case),
        _ => None,
    };
    #[cfg(not(target_os = "linux"))]
    let url_attempt = false;
    #[cfg(target_os = "linux")]
    let url_attempt = url_case.is_some();
    // Queue for the shared body slot before any grant or lease starts to age.
    #[cfg(target_os = "linux")]
    let _serial_retention =
        url_attempt.then(|| crate::url_source::URL_WAVE_TEST_LOCK.blocking_lock());
    #[cfg(target_os = "linux")]
    let url_accepted = matches!(url_case, Some(UrlCase::Accept | UrlCase::ExpireAfterAccept));
    #[cfg(target_os = "linux")]
    let url_stopped = url_case.and_then(|case| match case {
        UrlCase::Retire => Some(1),
        UrlCase::ExpireAfterAccept => Some(3),
        _ => None,
    });
    #[cfg(not(target_os = "linux"))]
    let url_stopped: Option<usize> = None;
    #[cfg(not(target_os = "linux"))]
    let url_accepted = false;
    #[cfg(target_os = "linux")]
    let seek_attempt = matches!(case, Composed::Seek(_) | Composed::Url(_));
    #[cfg(not(target_os = "linux"))]
    let seek_attempt = false;
    #[cfg(target_os = "linux")]
    let seek_backward = matches!(case, Composed::Seek(SeekCase::Backward));
    #[cfg(not(target_os = "linux"))]
    let seek_backward = false;
    #[cfg(target_os = "linux")]
    let seek_accepted = seek_backward || matches!(case, Composed::Seek(SeekCase::Accept));
    #[cfg(not(target_os = "linux"))]
    let seek_accepted = false;
    #[cfg(target_os = "linux")]
    let seek_clock_lost = matches!(
        case,
        Composed::Seek(SeekCase::LoseClockAtApply | SeekCase::LoseClockAfterDenial)
    );
    #[cfg(not(target_os = "linux"))]
    let seek_clock_lost = false;
    #[cfg(target_os = "linux")]
    let seek_service_retired = matches!(case, Composed::Seek(SeekCase::AuthorityClockUnavailable));
    #[cfg(not(target_os = "linux"))]
    let seek_service_retired = false;
    // The accepted seek at frame 97 stages [97,145) and [145,193), then
    // must decode a third packet [193,241) from the new selection.
    let raw: Vec<i16> = (if seek_attempt { -241..241 } else { -147..147 }).collect();
    let pcm = wave(2, &raw);
    #[cfg(target_os = "linux")]
    let sealed_required = seek_attempt && url_case != Some(UrlCase::Unsealed);
    #[cfg(not(target_os = "linux"))]
    let sealed_required = false;
    let ordinary = (!sealed_required).then(|| Fixture::new(&pcm).open().unwrap());
    #[cfg(target_os = "linux")]
    let sealed = sealed_required.then(|| sealed_seek_wave(&pcm));
    #[cfg(target_os = "linux")]
    let wave = sealed
        .as_ref()
        .map_or_else(|| ordinary.as_ref().unwrap(), |wave| wave.wave());
    #[cfg(not(target_os = "linux"))]
    let wave = ordinary.as_ref().unwrap();
    let (mut clock, ptp, owner, control, mut render) = fixture();
    let mut output = session_output_at(48, START);
    let aborted = AtomicBool::new(false);
    let g = 1.try_into().unwrap();
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_nonblocking(true).unwrap();
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.set_nonblocking(true).unwrap();
    tx.connect(rx.local_addr().unwrap()).unwrap();
    let generations = Generations {
        source: g,
        target: g,
        graph: g,
        roster: g,
        route: g,
        clock: g,
    };
    let (catalog, mut route) = if url_attempt {
        Route::new_with_sources(
            ["source", "target", "graph"],
            wave,
            &owner,
            (SOURCE, TAP),
            generations,
            Sink::Loopback(tx),
            Some("url"),
        )
    } else {
        Route::new(
            ["source", "target", "graph"],
            wave,
            &owner,
            (SOURCE, TAP),
            generations,
            Sink::Loopback(tx),
        )
    }
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("https://{address}");
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let leaf = certificate.cert.into();
    let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into();
    let sources = ["source", "url"];
    let acl = AccessList::new(
        &["target"],
        &sources[..1 + usize::from(url_attempt)],
        &["graph"],
        &[],
    )
    .unwrap();
    fn start_service(
        listener: TcpListener,
        origin: &str,
        leaf: rustls::pki_types::CertificateDer<'static>,
        key: rustls::pki_types::PrivateKeyDer<'static>,
        catalog: SessionCatalog,
        acl: AccessList,
    ) -> (
        Arc<crate::lan_service::State>,
        Option<LocalService>,
        crate::lan::GrantId,
        Secret,
    ) {
        let service =
            LocalService::start_with_sessions(listener, origin, leaf, key, catalog).unwrap();
        let grant = service
            .issue_grant(crate::lan::Permission::Control, acl)
            .unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&grant.envelope).unwrap();
        let secret = Secret::parse(envelope["grant"].as_str().unwrap()).unwrap();
        (Arc::clone(&service.state), Some(service), grant.id, secret)
    }
    #[cfg(target_os = "linux")]
    let (state_owner, service, grant_id, secret) = if seek_attempt {
        let state =
            crate::lan_service::State::seek_fixture(address, &origin, leaf, key, catalog).unwrap();
        let grant = {
            let mut authority = state.authority().unwrap();
            let now = ClockSample::now().unwrap();
            authority
                .issue(now, crate::lan::Permission::Control, acl)
                .unwrap()
        };
        (state, None, grant.id, grant.secret)
    } else {
        start_service(listener, &origin, leaf, key, catalog, acl)
    };
    #[cfg(not(target_os = "linux"))]
    let (state_owner, service, grant_id, secret) =
        start_service(listener, &origin, leaf, key, catalog, acl);
    let state = &state_owner;
    let (pair, id, entry, revision, url_entry) = {
        let mut authority = state.authority().unwrap();
        let now = ClockSample::now().unwrap();
        let pair = authority
            .redeem(
                now,
                &secret,
                &Secret::parse(&URL_SAFE_NO_PAD.encode([8; 32])).unwrap(),
            )
            .unwrap();
        let user = authority.authenticate(now, &pair.access_token).unwrap();
        let mut guard = state.sessions.as_ref().unwrap().lock().unwrap();
        let sessions = &mut *guard;
        let id = sessions
            .control
            .create(0, SessionAuthority::new(pair.controller_id), now.monotonic)
            .unwrap()
            .id
            .clone();
        let s = sessions
            .control
            .edit(
                0,
                Edit::Enqueue {
                    source: sessions.catalog.source("source").unwrap(),
                    before: None,
                },
                now.monotonic,
            )
            .unwrap();
        let entry = s.queue[0].id.clone();
        if url_attempt {
            sessions
                .control
                .edit(
                    0,
                    Edit::Enqueue {
                        source: sessions.catalog.source("url").unwrap(),
                        before: None,
                    },
                    now.monotonic,
                )
                .unwrap();
        }
        let s = &sessions.control.sessions[0];
        let url_entry = s.queue.get(1).map(|e| e.id.clone());
        let revision = tag(
            &id,
            pair.controller_id,
            s.revision,
            user.binding_revision(),
            true,
        );
        (pair, id, entry, revision, url_entry)
    };
    let admission = ws::Admission::new(
        state,
        Secret::parse(pair.access_token.expose()).unwrap(),
        false,
        true,
        false,
    )
    .unwrap();
    let fence = Arc::new(HandoffFence::default());
    let held = matches!(case, Composed::ExpireResource);
    const LEASE: Duration = Duration::from_secs(8);
    const CLOSE_BOUND: Duration = Duration::from_secs(18);
    let expiry = Instant::now() + if held { LEASE } else { Duration::from_secs(30) };
    let preparing = route
        .begin(
            state,
            &admission,
            Request {
                session: &id,
                entry: &entry,
                if_match: &revision,
                key: "00000000-0000-4000-8000-000000000001",
                deadline: expiry,
            },
            ResourceLease {
                fence: &fence,
                expires: expiry,
            },
        )
        .unwrap();
    let mut bytes = [0; 205];
    let mut scratch = [0.; 96];
    let schedule = worker::FixtureSchedule::new(NOW);
    let running = preparing.stage_and_commit(
        &admission,
        Output {
            control: &control,
            render: &mut render,
            output: &mut output,
            cancelled: &aborted,
            scratch: &mut scratch,
            frame: 1,
            budget: BUDGET,
            gap: 500_000.try_into().unwrap(),
            ssrc: 7,
            sequence: 65534,
        },
        &mut clock,
        &schedule,
        || {
            assert_eq!(
                rx.recv(&mut bytes).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert!(state
                .sessions
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .control
                .sessions[0]
                .active
                .is_none());
            if matches!(case, Composed::RevokeCredential) {
                assert!(service.as_ref().unwrap().revoke_grant(grant_id).unwrap());
            }
        },
    );
    if matches!(case, Composed::RevokeCredential) {
        assert!(matches!(
            running,
            Err(StartError::Problem(Problem::Unauthenticated))
        ));
        assert!(fence.is_drained());
        assert!(!owner.reserved_in_fixture());
        assert_eq!(
            state
                .sessions
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .control
                .sessions[0]
                .revision,
            1
        );
        assert_eq!(
            rx.recv(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        return;
    }
    let mut running = running.unwrap();
    assert_eq!(
        running.receipt(&admission).unwrap().revision,
        2 + u64::from(url_attempt)
    );
    // Controller revocation after commit must not revoke the independent owner.
    if let Some(service) = &service {
        assert!(service.revoke_grant(grant_id).unwrap());
    }
    assert!(!fence.revoked());
    let (sender, inbox) = worker::clock_slot(&fence);
    assert!(sender.submit(Capture {
        epoch: ptp.epoch(),
        source: clock_source(),
        servo: Servo::LockedFollower,
        ptp_timescale: true,
        time_traceable: true,
        frequency_traceable: true,
        hardware_timestamping: true,
        before_ns: 101_000_000,
        after_ns: 101_000_100,
        frame: 4848,
        phc_tai_ns: 1_101_000_000,
        offset_ns: -50,
        clock_error_ns: 100.try_into().unwrap(),
        latch_error_ns: 50.try_into().unwrap(),
    }));
    let cancelled = matches!(case, Composed::RetireRoute);
    if cancelled {
        assert!(fence.revoke());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let (end, cost) = if held {
        // Keep the actual clock sender alive: expiry must close the fence
        // through the real control-plane alarm, not through sender Drop.
        let schedule = worker::FixtureSchedule::with_event_timeout(
            101_000_100,
            CLOSE_BOUND + Duration::from_secs(5),
        );
        let (entered, loaned) = std::sync::mpsc::sync_channel(1);
        let (resume, release) = std::sync::mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let fence = &fence;
            let owner = &owner;
            let rx = &rx;
            scope.spawn(move || {
                loaned.recv_timeout(LEASE).unwrap();
                assert!(Instant::now() < expiry);
                assert!(!fence.revoked());
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                rt.block_on(async {
                    tokio::time::timeout(CLOSE_BOUND, sender.owner_closed())
                        .await
                        .unwrap();
                });
                assert!(Instant::now() >= expiry);
                assert!(fence.is_drained());
                assert!(owner.reserved_in_fixture());
                {
                    let sessions = state.sessions.as_ref().unwrap().lock().unwrap();
                    assert_eq!(sessions.control.sessions[0].revision, 2);
                    assert!(sessions.control.sessions[0].active.is_some());
                }
                assert_eq!(
                    rx.recv(&mut [0; 205]).unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
                resume.send(()).unwrap();
            });
            running.run_with_decoder(&mut clock, &ptp, &schedule, inbox, &runtime, move |job| {
                entered.send(()).unwrap();
                release
                    .recv_timeout(CLOSE_BOUND + Duration::from_secs(10))
                    .unwrap();
                job.decode()
            })
        })
    } else if url_attempt {
        #[cfg(not(target_os = "linux"))]
        unreachable!();
        #[cfg(target_os = "linux")]
        {
            let result = url_tests::drive(
                url_case.unwrap(),
                running,
                &mut clock,
                &ptp,
                inbox,
                &runtime,
                &admission,
                state,
                &id,
                &entry,
                url_entry.as_deref().unwrap(),
                &fence,
                expiry,
                grant_id,
                &rx,
                &raw,
            );
            drop(sender);
            result
        }
    } else if seek_attempt {
        #[cfg(not(target_os = "linux"))]
        unreachable!();
        #[cfg(target_os = "linux")]
        {
            let Composed::Seek(case) = case else {
                unreachable!();
            };
            let deadline = Instant::now() + Duration::from_secs(4);
            let observed = Cell::new(false);
            let dirty = state
                .sessions
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .watches
                .track_detail_for_fixture(&id, pair.controller_id);
            let inner = worker::FixtureSchedule::new(101_000_100);
            let schedule = ObserveSeek {
                inner: if matches!(case, SeekCase::Stale | SeekCase::Contended) {
                    inner
                } else {
                    inner.with_seek_ready()
                },
                observe: || {
                    let sessions = state.sessions.as_ref().unwrap().lock().unwrap();
                    let session = &sessions.control.sessions[0];
                    assert_eq!(session.queue[0].id, entry);
                    assert!(matches!(sessions.receipts[0].kind, Committed::Started(2)));
                    let active = session.active.as_ref().unwrap();
                    assert_eq!(active.start_revision, 2);
                    assert!(Arc::ptr_eq(&active.fence, &fence));
                    let status = Sessions::status_projection(session, "test");
                    assert_eq!(status["activeEntryId"], entry);
                    assert_eq!(status["presentation"]["state"], "unknown");
                    match session.revision {
                        2 => {
                            assert!(!dirty());
                            assert_eq!(status["contentGeneration"], "g2");
                        }
                        3 if seek_accepted => {
                            assert!(dirty());
                            assert_eq!(status["contentGeneration"], "g3");
                            observed.set(true);
                        }
                        revision => panic!("unexpected live revision {revision}"),
                    }
                },
                revoke: || {
                    let mut authority = state.authority().unwrap();
                    let now = ClockSample::now().unwrap();
                    assert!(authority.revoke_grant(now, grant_id));
                    assert!(!fence.revoked());
                },
                case,
                deadline,
                publish: Cell::new(0),
                apply: Cell::new(0),
                expired: Cell::new(false),
                lost: Cell::new(false),
                authority: &state.authority,
                held_authority: std::cell::RefCell::new(None),
                prepared: Cell::new(0),
                staged: Cell::new(0),
            };
            let result = running.run_with_seek(
                &mut clock,
                &ptp,
                &schedule,
                inbox,
                &runtime,
                &admission,
                composition::SeekIntent {
                    expected_revision: if case == SeekCase::Stale { 1 } else { 2 },
                    programme: START + 48,
                    frame: if seek_backward { 0 } else { 97 },
                    deadline,
                },
            );
            assert!(schedule.held_authority.borrow().is_none());
            assert_eq!(schedule.prepared.get(), 1, "{case:?}: {result:?}");
            assert_eq!(
                schedule.staged.get(),
                u32::from(case != SeekCase::Stale),
                "{case:?}: {result:?}"
            );
            assert_eq!(
                schedule.publish.get(),
                u32::from(!matches!(case, SeekCase::Stale | SeekCase::Contended)),
                "{case:?}: {result:?}"
            );
            assert_eq!(
                schedule.apply.get(),
                u32::from(matches!(
                    case,
                    SeekCase::Accept
                        | SeekCase::Backward
                        | SeekCase::ExpireAtApply
                        | SeekCase::LoseClockAtApply
                )),
                "{case:?}: {result:?}"
            );
            assert_eq!(observed.get(), seek_accepted, "{case:?}: {result:?}");
            drop(sender);
            result
        }
    } else {
        let schedule = worker::FixtureSchedule::new(101_000_100);
        let result = running.run(&mut clock, &ptp, &schedule, inbox, &runtime);
        drop(sender);
        result
    };
    #[cfg(not(target_os = "linux"))]
    let _ = url_entry;
    let expected = if let Some(packets) = url_stopped {
        assert!(matches!(end, worker::End::Retired), "{end:?}, {cost:?}");
        assert_eq!(
            (cost.packets, cost.captures),
            (packets.try_into().unwrap(), 1)
        );
        packets
    } else if held {
        assert!(matches!(end, worker::End::Retired), "{end:?}, {cost:?}");
        assert_eq!((cost.decode_loans, cost.packets), (1, 0));
        0
    } else if cancelled {
        assert!(matches!(end, worker::End::Retired), "{end:?}, {cost:?}");
        assert_eq!((cost.packets, cost.captures), (0, 0));
        0
    } else if seek_clock_lost {
        assert!(
            matches!(end, worker::End::MonotonicLost),
            "{end:?}, {cost:?}"
        );
        assert_eq!((cost.packets, cost.captures), (1, 1));
        1
    } else if seek_service_retired {
        assert!(matches!(end, worker::End::Retired), "{end:?}, {cost:?}");
        assert_eq!((cost.packets, cost.captures), (1, 1));
        1
    } else {
        assert!(matches!(end, worker::End::Finished), "{end:?}, {cost:?}");
        let packets = if url_accepted {
            5
        } else if seek_backward {
            6 // One old packet, then five full packets from source frame zero.
        } else if seek_accepted {
            4
        } else if seek_attempt {
            5
        } else {
            3
        };
        assert_eq!(
            (cost.packets, cost.captures),
            (packets.try_into().unwrap(), 1)
        );
        packets
    };
    assert!(cost.polls < 20);
    // A successful UDP send does not guarantee immediate loopback readability.
    // Only wait for expected packets, after the worker has returned.
    if expected > 0 {
        rx.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        rx.set_nonblocking(false).unwrap();
    }
    for i in 0..expected {
        let n = rx
            .recv(&mut bytes)
            .unwrap_or_else(|err| panic!("{case:?}: packet {} of {expected}: {err}", i + 1));
        assert_eq!(n, 204);
        let p = Packet::parse(&bytes[..n]).unwrap();
        assert_eq!(p.sequence, 65534u16.wrapping_add(i as u16));
        assert_eq!(p.timestamp, 48_000 + START as u32 + 17 + 48 * i as u32);
        if url_accepted && i >= 2 {
            let source_frame = 97 + 48 * (i - 2);
            assert!(p.payload.iter().copied().eq((1000 + 2 * source_frame as i16
                ..1000 + 2 * source_frame as i16 + 96)
                .flat_map(|s| s.to_be_bytes())));
        } else {
            let source_frame = if seek_backward && i > 0 {
                48 * (i - 1)
            } else {
                1 + 48 * (i + usize::from(seek_accepted && i > 0))
            };
            assert!(p
                .payload
                .iter()
                .copied()
                .eq(raw[2 * source_frame..2 * source_frame + 96]
                    .iter()
                    .flat_map(|s| s.to_be_bytes())));
        }
    }
    if expected > 0 {
        rx.set_nonblocking(true).unwrap();
    }
    assert_eq!(
        rx.recv(&mut bytes).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(fence.is_drained());
    assert!(!owner.reserved_in_fixture());
    let sessions = state.sessions.as_ref().unwrap().lock().unwrap();
    let session = &sessions.control.sessions[0];
    let terminal = 3 + u64::from(seek_accepted || url_accepted) + u64::from(url_attempt);
    assert_eq!(session.revision, terminal);
    assert!(session.active.is_none());
    assert!(session.changes.iter().map(|&(rev, _)| rev).eq(0..=terminal));
    assert!(
        matches!(sessions.receipts[0].kind, Committed::Started(v) if v == 2 + u64::from(url_attempt))
    );
}

#[test]
#[ignore = "host-sensitive real timer/decoder timing; no hardware or scheduling claim"]
fn registered_worker_cost_probe() {
    let n = 24;
    let before = Instant::now();
    for _ in 0..n {
        run_with_timing(Forecast::Worker, Timing::TokioTimer);
    }
    println!("mean {:?} over {n} authorized WAV → event worker → real UDP runs (includes Tokio timers, not the production alarm, synthetic admission, OS loopback and test setup)", before.elapsed()/n);
}

/// Run on the target host with `--ignored --nocapture`. It asserts only that
/// the stream completes, so read the printed lateness for a pacing claim.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "host-sensitive real clock; runs for several seconds"]
fn kernel_timer_paces_a_sustained_loopback_stream() {
    run_with_timing(Forecast::Worker, Timing::KernelTimer(5_000));
}

#[test]
fn real_authorized_wav_stream_and_fail_closed_publication() {
    for fault in [
        Forecast::Good,
        Forecast::LostReceipt,
        Forecast::ClockLost,
        Forecast::OwnerDropped,
        Forecast::EndOfFile,
        Forecast::Replaced,
        Forecast::Stale,
        Forecast::Cancel,
        Forecast::Revoke,
        Forecast::Expired,
        Forecast::BeforeCompletion,
        Forecast::GraphDenied,
        Forecast::SourceDenied,
        Forecast::TargetDenied,
        Forecast::BindingChanged,
    ] {
        run(fault);
    }
}

#[test]
#[ignore = "synthetic owner composition performance sample"]
fn authorized_stream_cost_probe() {
    let n = 100u32;
    let before = Instant::now();
    for _ in 0..n {
        run(Forecast::Good);
    }
    println!("complete fixture mean {:?} (includes pairing, file creation, model clock, scoped decoder threads and 3 captured packets)", before.elapsed()/n);
}
