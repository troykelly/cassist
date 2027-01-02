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
    frame: i64,
    due: u64,
    pcm: [f32; 2],
}

pub(super) struct Worker {
    pcm: Box<[Option<Sample>]>,
    due: u64,
    initial: RtpStart,
    next: u64,
    origin: i64,
    committed: bool,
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
            origin: 0,
            committed: false,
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
                if cell.is_some_and(|s| s.frame >= wire) {
                    *cell = None;
                }
            }
        }
        if !self.committed && wire < self.origin {
            self.origin = wire;
            self.due = line.due.ns();
        }
        self.generation = generation;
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
            let frame = entry.wire + offset as i64;
            if frame < head {
                self.late = self.late.saturating_add(1);
                continue;
            }
            if frame - head >= WINDOW as i64 {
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

    fn frame(&self, packet: u64) -> Option<i64> {
        self.origin
            .checked_add(i64::try_from(packet).ok()?.checked_mul(FRAMES as i64)?)
    }

    // The CAS and the renderer's generation increment are ordered on one
    // atomic. A newer line wins before admission, never after it.
    fn commit(&mut self, status: &Status) -> bool {
        let expected = self.generation | u64::from(self.committed);
        if status.close.load(Ordering::Acquire)
            || status
                .accepted
                .compare_exchange(
                    expected,
                    self.generation | 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
        {
            return false;
        }
        self.committed = true;
        true
    }

    /// One send at most. Return the delay before checking the queue again.
    pub(super) fn tick(
        &mut self,
        now: u64,
        status: &Status,
        mut send: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Option<u64> {
        add(&status.stale_frames, std::mem::take(&mut self.late));
        if self.generation == 0 {
            return Some(IDLE);
        }
        if self.generation != status.accepted.load(Ordering::Acquire) & !1 {
            return Some(0);
        }
        // A late wakeup still leaves the whole transport delay to recover.
        // Correct before expiring: even a few microseconds can decide whether
        // a slot is still useful. Outside the ring no correction can remain.
        let mut skipped = 0u64;
        let mut next = self.next;
        let mut predicted = self.due;
        let (first, due) = loop {
            let first = self.frame(next)?;
            let mut due = predicted;
            // At most ceil(WINDOW/FRAMES) packets can hold queued PCM. A
            // sample's absolute phase avoids rounding per-block increments.
            // Missing slots coast at the nominal rate.
            if skipped < WINDOW.div_ceil(FRAMES) as u64 {
                for offset in 0..FRAMES {
                    let frame = first + offset as i64;
                    if let Some(s) = self.pcm[frame as usize % WINDOW].filter(|s| s.frame == frame)
                    {
                        let observed = s.due.saturating_sub(frame_ns(offset as u64)?);
                        due = observed.clamp(
                            predicted.saturating_sub(SLEW),
                            predicted.saturating_add(SLEW),
                        );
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
            next = next.checked_add(count)?;
            predicted = due.checked_add(count.checked_mul(PERIOD)?)?;
            skipped += count;
        };
        if skipped != 0 {
            if !self.commit(status) {
                return Some(0);
            }
            self.next = next;
            self.due = predicted;
            add(&status.skipped_packets, skipped);
            add(
                &status.skipped_frames,
                skipped.saturating_mul(FRAMES as u64),
            );
        }
        status.cursor.store(first as u64, Ordering::Release);
        let gate = due.saturating_sub(self.delay).max(self.earliest);
        if now < gate {
            return Some((gate - now).min(MAX_SLEEP));
        }
        let end = first.checked_add(FRAMES as i64)?;
        let mut pcm = [0.; FRAMES * 2];
        let mut silence = 0;
        for (offset, pair) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let frame = first + offset as i64;
            if let Some(sample) = self.pcm[frame as usize % WINDOW].filter(|s| s.frame == frame) {
                pair.copy_from_slice(&sample.pcm);
            } else {
                silence += 1;
            }
        }
        let mut packetizer = Packetizer::new(
            L16::new(96, RATE as u32, 2, FRAMES).ok()?,
            0,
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
            .push(0..FRAMES as u64, &pcm, |bytes| {
                // A concurrently accepted line fences queued work. A syscall
                // already admitted by these observations cannot be recalled.
                if self.commit(status) {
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
            status.cursor.store(end as u64, Ordering::Release);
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
