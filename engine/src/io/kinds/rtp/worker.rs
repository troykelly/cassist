// SPDX-License-Identifier: Apache-2.0
use super::*;
use std::collections::VecDeque;

const MAX_PHASES: usize = WINDOW / FRAMES + 3;
const MAX_SLEEP: u64 = 1_000_000;

#[derive(Clone, Copy)]
struct Sample {
    frame: u64,
    due: u64,
    pcm: [f32; 2],
}

/// Changes pacing, not the wire timestamp or packet grid.
#[derive(Clone, Copy)]
struct Phase {
    packet: u64,
    at: u64,
}
impl Phase {
    fn at(self, packet: u64) -> Option<u64> {
        self.at
            .checked_add(packet.checked_sub(self.packet)?.checked_mul(PERIOD)?)
    }
}

pub(super) struct Worker {
    pcm: Box<[Option<Sample>]>,
    phases: VecDeque<Phase>,
    initial: RtpStart,
    origin: u64,
    next: u64,
    generation: u64,
    delay: u64,
    earliest: u64,
}

impl Worker {
    pub(super) fn new(initial: RtpStart, delay: u64) -> Self {
        Self {
            pcm: vec![None; WINDOW].into_boxed_slice(),
            phases: VecDeque::with_capacity(MAX_PHASES),
            initial,
            origin: 0,
            next: 0,
            generation: 0,
            delay,
            earliest: 0,
        }
    }

    fn frame(&self, packet: u64) -> Option<u64> {
        self.origin.checked_add(packet.checked_mul(FRAMES as u64)?)
    }

    fn line(&mut self, line: Line, generation: u64) -> Option<()> {
        if self.generation == 0 {
            self.origin = line.first;
        } else {
            // A line replaces the overlapping tail, not the unsent prefix.
            for cell in &mut self.pcm {
                if cell.is_some_and(|s| s.frame >= line.first || s.due >= line.due.ns()) {
                    *cell = None;
                }
            }
        }
        let delta = line.first.checked_sub(self.origin)?;
        let packet = delta.div_ceil(FRAMES as u64).max(self.next);
        let offset = self.frame(packet)?.checked_sub(line.first)?;
        let proposed = line
            .due
            .ns()
            .checked_add(frame_ns(offset)?)?
            .checked_sub(self.delay)?;
        // Advancing the send clock across a discontinuity could put two
        // packets in the same slot. Keep the old cadence on earlier edits.
        let at = if let Some(prior) = self.phases.back() {
            proposed.max(prior.at(packet)?)
        } else {
            proposed
        };
        if self.phases.back().is_some_and(|p| p.packet == packet) {
            self.phases.pop_back();
        }
        if self.phases.len() >= MAX_PHASES {
            return None;
        }
        self.phases.push_back(Phase { packet, at });
        self.generation = generation;
        Some(())
    }

    fn block(&mut self, entry: &Entry) -> Option<()> {
        if entry.generation != self.generation {
            return None;
        }
        let head = self.frame(self.next)?;
        for (offset, pair) in entry.samples[..entry.frames * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
        {
            let frame = entry.first + offset as u64;
            if frame < head || frame - head >= WINDOW as u64 {
                continue;
            }
            self.pcm[frame as usize % WINDOW] = Some(Sample {
                frame,
                due: entry.due.ns() + frame_ns(offset as u64)?,
                pcm: [pair[0], pair[1]],
            });
        }
        Some(())
    }

    pub(super) fn drain(&mut self, queue: &mut Emptier<Entry>) -> Option<()> {
        // At most one full prefix cut and eight queued items per turn.
        let mut cut = false;
        for _ in 0..SLOTS {
            let Some(took) = queue.front(|entry| {
                if let Some(line) = entry.line {
                    if cut {
                        return Some(false);
                    }
                    self.line(line, entry.generation)?;
                    cut = true;
                } else {
                    self.block(entry)?;
                }
                Some(true)
            }) else {
                break;
            };
            if !took? {
                break;
            }
            queue.drop_front();
        }
        Some(())
    }

    /// One send at most. Return the delay before checking the queue again.
    pub(super) fn tick(
        &mut self,
        now: u64,
        status: &Status,
        mut send: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Option<u64> {
        if self.generation == 0 || self.generation != status.accepted.load(Ordering::Acquire) {
            return Some(MAX_SLEEP);
        }
        let mut skipped = 0u64;
        // Pop at most MAX_PHASES transitions, skipping arbitrarily long
        // expired intervals arithmetically rather than encoding catch-up PCM.
        let at = loop {
            if self.phases.get(1).is_some_and(|p| p.packet <= self.next) {
                self.phases.pop_front();
                continue;
            }
            let at = self.phases.front()?.at(self.next)?;
            let expired = now.saturating_sub(at) / PERIOD;
            if expired == 0 {
                break at;
            }
            let count = self
                .phases
                .get(1)
                .map_or(expired, |p| expired.min(p.packet - self.next));
            self.next = self.next.checked_add(count)?;
            skipped = skipped.checked_add(count)?;
        };
        let first = self.frame(self.next)?;
        status.cursor.store(first, Ordering::Release);
        add(&status.late_packets, skipped);
        let gate = at.max(self.earliest);
        if now < gate {
            return Some((gate - now).min(MAX_SLEEP));
        }
        let end = first.checked_add(FRAMES as u64)?;
        let mut pcm = [0.; FRAMES * 2];
        let mut silence = 0;
        for (offset, pair) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let frame = first + offset as u64;
            if let Some(sample) = self.pcm[frame as usize % WINDOW].filter(|s| s.frame == frame) {
                pair.copy_from_slice(&sample.pcm);
            } else {
                silence += 1;
            }
        }
        let mut packetizer = Packetizer::new(
            L16::new(96, RATE as u32, 2, FRAMES).ok()?,
            first,
            RtpStart {
                ssrc: self.initial.ssrc,
                sequence: self.initial.sequence.wrapping_add(self.next as u16),
                timestamp: self
                    .initial
                    .timestamp
                    .wrapping_add((self.next as u32).wrapping_mul(FRAMES as u32)),
            },
        );
        let mut attempted = false;
        packetizer
            .push(first..end, &pcm, |bytes| {
                // A concurrently accepted line fences queued work. A syscall
                // already admitted by these observations cannot be recalled.
                if !status.close.load(Ordering::Acquire)
                    && self.generation == status.accepted.load(Ordering::Acquire)
                {
                    attempted = true;
                    if send(bytes).is_err() {
                        add(&status.send_errors, 1);
                    }
                }
            })
            .ok()?;
        if attempted {
            add(&status.silence_frames, silence);
            self.next = self.next.checked_add(1)?;
            status.cursor.store(end, Ordering::Release);
            // The next nominal slot can still run after ordinary wake jitter.
            self.earliest = at.checked_add(PERIOD)?;
        }
        Some(MAX_SLEEP)
    }

    pub(super) fn run(
        &mut self,
        mut queue: Emptier<Entry>,
        status: &Status,
        mut send: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) {
        while !status.close.load(Ordering::Acquire) {
            if self.drain(&mut queue).is_none() {
                return;
            }
            let now = RawTime::now().ns();
            let Some(wait) = self.tick(now, status, &mut send) else {
                return;
            };
            thread::sleep(Duration::from_nanos(wait));
        }
    }
}
