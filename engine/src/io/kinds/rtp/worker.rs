// SPDX-License-Identifier: Apache-2.0
use super::*;
// 2,000 ppm covers clock drift plus the owner's 900 ppm glide. Limit
// corrections to the *absolute* observed phase error, not a rounded rate.
const SLEW: u64 = PERIOD / 500;
const IDLE: u64 = 5_000_000;
const MAX_SLEEP: u64 = 2_000_000;
const RECOVERY: u64 = PERIOD / 2;

#[derive(Clone, Copy)]
struct Sample {
    frame: u64,
    due: u64,
    pcm: [f32; 2],
}

pub(super) struct Worker {
    pcm: Box<[Option<Sample>]>,
    due: u64,
    initial: RtpStart,
    next: u64,
    generation: u64,
    delay: u64,
    earliest: u64,
    late: u64,
}

impl Worker {
    pub(super) fn new(initial: RtpStart, delay: u64) -> Self {
        Self {
            pcm: vec![None; WINDOW].into_boxed_slice(),
            due: 0,
            initial,
            next: 0,
            generation: 0,
            delay,
            earliest: 0,
            late: 0,
        }
    }

    fn line(&mut self, line: Line, wire: i64, generation: u64) {
        if self.generation == 0 {
            self.due = line.due.ns();
        } else {
            // A seek changes programme coordinates, never the wire grid.
            // Preserve everything before the cut, including partial packets.
            for cell in &mut self.pcm {
                if cell.is_some_and(|s| i128::from(s.frame) >= i128::from(wire)) {
                    *cell = None;
                }
            }
        }
        self.generation = generation;
    }

    fn block(&mut self, entry: &Entry) -> Option<()> {
        if entry.generation != self.generation {
            return None;
        }
        let head = self.next.checked_mul(FRAMES as u64)?;
        for (offset, pair) in entry.samples[..entry.frames * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
        {
            let Ok(frame) = u64::try_from(entry.wire + offset as i64) else {
                self.late = self.late.saturating_add(1);
                continue;
            };
            if frame < head {
                self.late = self.late.saturating_add(1);
                continue;
            }
            if frame - head >= WINDOW as u64 {
                return None;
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
                    self.line(line, entry.wire, entry.generation);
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
        add(&status.late_frames, std::mem::take(&mut self.late));
        if self.generation == 0 {
            return Some(IDLE);
        }
        if self.generation != status.accepted.load(Ordering::Acquire) {
            return Some(0);
        }
        // A late wakeup still leaves the whole transport delay to recover.
        // Correct before expiring: even a few microseconds can decide whether
        // a slot is still useful. Outside the ring no correction can remain.
        let mut skipped = 0u64;
        let (first, due) = loop {
            let first = self.next.checked_mul(FRAMES as u64)?;
            let mut due = self.due;
            // At most ceil(WINDOW/FRAMES) packets can hold queued PCM. A
            // sample's absolute phase avoids rounding per-block increments.
            // Missing slots coast at the nominal rate.
            if skipped < WINDOW.div_ceil(FRAMES) as u64 {
                for offset in 0..FRAMES {
                    let frame = first + offset as u64;
                    if let Some(s) = self.pcm[frame as usize % WINDOW].filter(|s| s.frame == frame)
                    {
                        let observed = s.due.saturating_sub(frame_ns(offset as u64)?);
                        due = observed
                            .clamp(self.due.saturating_sub(SLEW), self.due.saturating_add(SLEW));
                        break;
                    }
                }
            }
            if now <= due {
                break (first, due);
            }
            let count = if skipped < WINDOW.div_ceil(FRAMES) as u64 {
                1
            } else {
                (now - due).div_ceil(PERIOD)
            };
            self.next = self.next.checked_add(count)?;
            self.due = due.checked_add(count.checked_mul(PERIOD)?)?;
            skipped += count;
        };
        status.cursor.store(first, Ordering::Release);
        add(&status.skipped_packets, skipped);
        add(&status.late_frames, skipped.saturating_mul(FRAMES as u64));
        let gate = due.saturating_sub(self.delay).max(self.earliest);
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
            self.due = due.checked_add(PERIOD)?;
            // At most twice nominal speed while recovering, even when a
            // scheduler stall leaves many useful slots inside the delay.
            self.earliest = now.checked_add(RECOVERY)?;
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
            if wait > 0 {
                thread::sleep(Duration::from_nanos(wait));
            }
        }
    }
}
