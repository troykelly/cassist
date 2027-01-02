// SPDX-License-Identifier: Apache-2.0
use crate::{
    bounded_queue::{queue, Emptier, Filler},
    io::{
        Block, Clock, Coding, Control, Fact, Format, Line, Opened, Output, OutputKind, RawTime,
        Reason, Samples, State, MAX_BLOCK_FRAMES,
    },
    rtp::{Group, Interface, Packetizer, RtpStart, L16},
};
use serde::{Deserialize, Serialize};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    num::{NonZeroU16, NonZeroU32},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const RATE: u64 = 48_000;
const FRAMES: usize = 240;
const PERIOD: u64 = 5_000_000;
const HANDOFF: u64 = PERIOD;
const SLOTS: usize = 8;
const WINDOW: usize = 8192;
const FORMAT: Format = Format {
    coding: Coding::Pcm,
    rate: NonZeroU32::new(48_000).unwrap(),
    channels: NonZeroU16::new(2).unwrap(),
};
const SETTINGS: Reason = Reason::new("rtp_settings_refused");
const UNAVAILABLE: Reason = Reason::new("rtp_output_unavailable");
const STOPPED: Reason = Reason::new("rtp_output_stopped");

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    destination: SocketAddrV4,
    interface: Ipv4Addr,
    source_port: u16,
    ttl: u8,
    loopback: bool,
    delay_ms: u16,
}

impl Settings {
    fn parse(value: &serde_json::Value) -> Result<(Self, Group), Reason> {
        let settings: Self = serde_json::from_value(value.clone()).map_err(|_| SETTINGS)?;
        if settings.source_port == 0 || settings.ttl > 1 || !(10..=100).contains(&settings.delay_ms)
        {
            return Err(SETTINGS);
        }
        let group = Group::new(
            settings.destination.into(),
            Interface::V4(settings.interface),
        )
        .map_err(|_| SETTINGS)?;
        Ok((settings, group))
    }

    fn delay(self) -> u64 {
        u64::from(self.delay_ms) * 1_000_000
    }
}

pub(super) struct Kind;
impl OutputKind for Kind {
    fn open(
        &self,
        value: &serde_json::Value,
        format: Format,
    ) -> Result<Opened<dyn Output>, Reason> {
        if format.coding != Coding::Pcm {
            return Err(Reason::new("rtp_format_refused"));
        }
        let (settings, group) = Settings::parse(value)?;
        let mut entropy = [0; 10];
        getrandom::fill(&mut entropy).map_err(|_| UNAVAILABLE)?;
        let start = RtpStart {
            ssrc: u32::from_ne_bytes(entropy[..4].try_into().unwrap()),
            sequence: u16::from_ne_bytes(entropy[4..6].try_into().unwrap()),
            timestamp: u32::from_ne_bytes(entropy[6..].try_into().unwrap()),
        };
        let tx = group
            .sender(
                SocketAddrV4::new(settings.interface, settings.source_port).into(),
                settings.ttl,
                settings.loopback,
            )
            .map_err(|_| UNAVAILABLE)?;
        let (mut stream, control, consumer) = halves(settings);
        let worker_control = control.clone();
        let mut worker = Worker::new(start, settings.delay());
        stream.thread = Some(
            thread::Builder::new()
                .name("cassist-rtp".into())
                .spawn(move || {
                    let _ending = Ending(worker_control.clone());
                    worker.run(consumer, &worker_control, |bytes| tx.send(bytes));
                })
                .map_err(|_| UNAVAILABLE)?,
        );
        Ok(Opened {
            stream: Box::new(stream),
            control,
        })
    }
}

fn add(counter: &AtomicU64, amount: u64) {
    // Each counter has exactly one writer. Readers only take snapshots.
    counter.store(
        counter.load(Ordering::Relaxed).saturating_add(amount),
        Ordering::Relaxed,
    );
}

struct Status {
    settings: Settings,
    // Generation in the high bits; the low bit commits the wire origin.
    accepted: AtomicU64,
    cursor: AtomicU64,
    close: AtomicBool,
    ended: AtomicBool,
    refused_frames: AtomicU64,
    silence_frames: AtomicU64,
    skipped_packets: AtomicU64,
    stale_frames: AtomicU64,
    skipped_frames: AtomicU64,
    send_errors: AtomicU64,
}
impl Control for Status {
    fn state(&self) -> State {
        if self.ended.load(Ordering::Acquire) {
            State::Ended(STOPPED)
        } else {
            // Socket and worker are ready to accept a line, not evidence of a listener.
            State::Running
        }
    }
    fn settings(&self) -> serde_json::Value {
        serde_json::to_value(self.settings).expect("serializable settings")
    }
    fn report(&self, each: &mut dyn FnMut(Fact)) -> bool {
        for (word, value) in [
            (Reason::new("frames_refused"), &self.refused_frames),
            (Reason::new("silence_frames"), &self.silence_frames),
            (Reason::new("packets_skipped"), &self.skipped_packets),
            (Reason::new("frames_late"), &self.stale_frames),
            (Reason::new("wire_frames_skipped"), &self.skipped_frames),
            (Reason::new("send_errors"), &self.send_errors),
        ] {
            each(Fact::Total {
                word,
                value: value.load(Ordering::Relaxed),
            });
        }
        true
    }
}
struct Ending(Arc<Status>);
impl Drop for Ending {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Release);
    }
}

struct Entry {
    line: Option<Line>,
    generation: u64,
    wire: i64,
    due: RawTime,
    frames: usize,
    samples: [f32; MAX_BLOCK_FRAMES * 2],
}
struct Stream {
    queue: Filler<Entry>,
    status: Arc<Status>,
    line: Option<Line>,
    end: u64,
    start: i64,
    provisional_head: i64,
    anchor: (i64, u64),
    generation: u64,
    blocked: bool,
    thread: Option<JoinHandle<()>>,
}
fn halves(settings: Settings) -> (Stream, Arc<Status>, Emptier<Entry>) {
    let (filler, consumer) = queue(SLOTS, || Entry {
        line: None,
        generation: 0,
        wire: 0,
        due: RawTime::default(),
        frames: 0,
        samples: [0.; MAX_BLOCK_FRAMES * 2],
    });
    let status = Arc::new(Status {
        settings,
        accepted: AtomicU64::new(0),
        cursor: AtomicU64::new(0),
        close: AtomicBool::new(false),
        ended: AtomicBool::new(false),
        refused_frames: AtomicU64::new(0),
        silence_frames: AtomicU64::new(0),
        skipped_packets: AtomicU64::new(0),
        stale_frames: AtomicU64::new(0),
        skipped_frames: AtomicU64::new(0),
        send_errors: AtomicU64::new(0),
    });
    (
        Stream {
            queue: filler,
            status: status.clone(),
            line: None,
            end: 0,
            start: 0,
            provisional_head: 0,
            anchor: (0, 0),
            generation: 0,
            blocked: true,
            thread: None,
        },
        status,
        consumer,
    )
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.status.close.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Stream {
    // Coordinates belong to a line only. Map a fresh line once, by its time
    // relative to the most recent timing observation, never by a transport
    // seek or by rounding every block length independently.
    fn position(&self, due: u64) -> i64 {
        if self.line.is_none() {
            return 0;
        }
        let delta = i128::from(due) - i128::from(self.anchor.1);
        let frames = (delta.abs() * i128::from(RATE) + 500_000_000) / 1_000_000_000;
        self.anchor.0 + (frames * delta.signum()) as i64
    }

    fn limit(&self) -> i64 {
        let head = if self.status.accepted.load(Ordering::Acquire) & 1 == 0 {
            self.provisional_head
        } else {
            self.status.cursor.load(Ordering::Acquire) as i64
        };
        head + WINDOW as i64
    }
}
impl Output for Stream {
    fn format(&self) -> Option<Format> {
        Some(FORMAT)
    }
    fn clock(&self) -> Option<Clock> {
        Some(Clock::Engine)
    }
    fn lead_ns(&self) -> u64 {
        self.status.settings.delay() + PERIOD + HANDOFF
    }

    fn begin(&mut self, line: Line) -> bool {
        if line.format != FORMAT
            || line.clock != Clock::Engine
            || line.reference_ns.is_some()
            || line.due.ns() < self.status.settings.delay()
            || line.due.ns().checked_add(PERIOD).is_none()
            || line.first.checked_add(WINDOW as u64).is_none()
            || self.line.is_some_and(|old| line.first < old.first)
            || self.status.ended.load(Ordering::Acquire)
        {
            return false;
        }
        let mut wire = self.position(line.due.ns());
        if let Some(old) = self.line.filter(|_| line.first == self.end) {
            if let Some(projected) = i64::try_from(line.first - old.first)
                .ok()
                .and_then(|delta| self.start.checked_add(delta))
            {
                let frames = i128::from(projected) - i128::from(self.anchor.0);
                let expected =
                    i128::from(self.anchor.1) + frames * 1_000_000_000 / i128::from(RATE);
                // Even continuation: route the existing frame coordinate,
                // leaving a small timing correction to the pacer.
                if (expected - i128::from(line.due.ns())).abs() <= 1_000_000 {
                    wire = projected;
                }
            }
        }
        if wire >= self.limit() {
            return false;
        }
        let Some(generation) = self.generation.checked_add(2) else {
            return false;
        };
        let accepted = self.queue.fill(|entry| {
            entry.line = Some(line);
            entry.wire = wire;
            entry.generation = generation;
            self.status.accepted.fetch_add(2, Ordering::AcqRel);
            true
        });
        self.blocked = !accepted;
        if accepted {
            self.provisional_head = self.provisional_head.min(wire);
            self.start = wire;
            self.anchor = (wire, line.due.ns());
            self.line = Some(line);
            self.end = line.first;
            self.generation = generation;
        }
        accepted
    }
    fn write(&mut self, block: Block<'_>) -> bool {
        let Samples::Pcm(samples) = block.samples else {
            return false;
        };
        let frames = samples.len() / 2;
        if self.blocked
            || self.line.is_none()
            || frames == 0
            || frames > MAX_BLOCK_FRAMES
            || samples.len() % 2 != 0
            || block.first < self.end
            || self.status.ended.load(Ordering::Acquire)
        {
            return false;
        }
        let Some(end) = block.first.checked_add(frames as u64) else {
            return false;
        };
        if block
            .due
            .ns()
            .checked_add(frame_ns(frames as u64).unwrap())
            .is_none()
        {
            return false;
        }
        let offset = block.first - self.line.unwrap().first;
        let Some(wire) = i64::try_from(offset)
            .ok()
            .and_then(|n| self.start.checked_add(n))
        else {
            return false;
        };
        if wire > self.limit() - frames as i64 {
            add(&self.status.refused_frames, frames as u64);
            return false;
        }
        let accepted = self.queue.fill(|entry| {
            entry.line = None;
            entry.generation = self.generation;
            entry.wire = wire;
            entry.due = block.due;
            entry.frames = frames;
            entry.samples[..samples.len()].copy_from_slice(samples);
            true
        });
        if accepted {
            self.anchor = (wire, block.due.ns());
        }
        self.end = end;
        if !accepted {
            add(&self.status.refused_frames, frames as u64);
        }
        accepted
    }
}

fn frame_ns(frames: u64) -> Option<u64> {
    u64::try_from(u128::from(frames) * 1_000_000_000 / u128::from(RATE)).ok()
}

#[path = "worker.rs"]
mod worker;
use worker::Worker;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
