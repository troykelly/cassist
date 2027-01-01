//! Post-primary PCM announcement stage for an existing live bus.
//!
//! Feed the same programme frame range and interleaved PCM that would otherwise
//! go to the encoder. This stage does not own the clock, sources, or playback.
//! Serialize commands and rendering on the same owner; the next sample is the
//! boundary for all commands. Tokens guard engine lifetime, not authentication.

use std::{
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
};

/// Process-local handle to the current attachment of one live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveSession(u64);

/// Process-local handle to one announcement, never recycled with its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Announcement(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Capacity,
    AlreadyLive,
    StaleSession,
    StaleAnnouncement,
    InvalidBlock,
    UnexpectedFrame,
    InvalidGain,
    InvalidClip,
    IdentityExhausted,
}

/// Allocation and runtime limits in the live bus's already-decoded PCM format.
pub struct Limits {
    pub channels: NonZeroUsize,
    pub max_block_frames: NonZeroUsize,
    pub max_announcements: NonZeroUsize,
    pub max_clip_frames: NonZeroUsize,
    /// Steps to the new target when the programme gets quieter.
    pub attack_frames: NonZeroU32,
    /// Steps to the new target when the programme gets louder.
    pub release_frames: NonZeroU32,
}

struct Playback {
    handle: Announcement,
    duck: f32,
    offset: usize,
    end: usize,
}

struct Slot {
    pcm: Vec<f32>,
    playing: Option<Playback>,
}

struct Envelope {
    from: f32,
    current: f32,
    target: f32,
    elapsed: u32,
    steps: u32,
}

impl Envelope {
    fn unity() -> Self {
        Self {
            from: 1.0,
            current: 1.0,
            target: 1.0,
            elapsed: 0,
            steps: 0,
        }
    }

    fn retarget(&mut self, target: f32, limits: &Limits) {
        if target == self.target {
            return;
        }
        self.from = self.current;
        self.target = target;
        self.elapsed = 0;
        self.steps = if target == self.current {
            0
        } else if target < self.current {
            limits.attack_frames.get()
        } else {
            limits.release_frames.get()
        };
    }

    fn apply(&mut self, channels: usize, pcm: &mut [f32], mut muted: impl FnMut(Range<usize>)) {
        let ramp_frames = ((self.steps - self.elapsed) as usize).min(pcm.len() / channels);
        let (ramp, steady) = pcm.split_at_mut(ramp_frames * channels);
        let mut zero_ramp: Option<Range<usize>> = None;
        if ramp_frames != 0 {
            // Keep every frame index exact and avoid underflowing a tiny
            // per-step gain. Round back to PCM gain precision only once.
            let from = f64::from(self.from);
            let slope = (f64::from(self.target) - from) / f64::from(self.steps);
            let lo = self.from.min(self.target);
            let hi = self.from.max(self.target);
            for (index, frame) in ramp.chunks_exact_mut(channels).enumerate() {
                self.elapsed += 1;
                self.current = if self.elapsed == self.steps {
                    self.target
                } else {
                    ((from + slope * f64::from(self.elapsed)) as f32).clamp(lo, hi)
                };
                if self.current == 0.0 {
                    zero_ramp.get_or_insert(index..index).end = index + 1;
                    frame.fill(0.0);
                } else {
                    for sample in frame {
                        *sample *= self.current;
                    }
                }
            }
        }
        if let Some(zero) = zero_ramp {
            muted(zero);
        }
        if self.current == 0.0 && !steady.is_empty() {
            muted(ramp_frames..ramp_frames + steady.len() / channels);
            steady.fill(0.0);
        } else if self.current != 1.0 {
            for sample in steady {
                *sample *= self.current;
            }
        }
    }
}

/// Bounded live overlay processor. Allocation occurs at construction, not on
/// clip admission or during render. One slot stores one complete short clip.
pub struct Mixer {
    limits: Limits,
    slots: Vec<Slot>,
    envelope: Envelope,
    session: Option<LiveSession>,
    head: u64,
}

impl Mixer {
    pub(crate) fn transparent(&self) -> bool {
        self.slots.iter().all(|slot| slot.playing.is_none()) && self.envelope.current == 1.0
    }

    pub fn new(limits: Limits) -> Result<Self, Error> {
        let slot_samples = limits
            .max_clip_frames
            .get()
            .checked_mul(limits.channels.get())
            .ok_or(Error::Capacity)?;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(limits.max_announcements.get())
            .map_err(|_| Error::Capacity)?;
        for _ in 0..limits.max_announcements.get() {
            let mut pcm = Vec::new();
            pcm.try_reserve_exact(slot_samples)
                .map_err(|_| Error::Capacity)?;
            slots.push(Slot { pcm, playing: None });
        }
        Ok(Self {
            limits,
            slots,
            envelope: Envelope::unity(),
            session: None,
            head: 0,
        })
    }

    /// Attach to an existing live session at its render head. This operation
    /// never takes over another attachment or starts a programme.
    pub fn begin_live(&mut self, start_frame: u64) -> Result<LiveSession, Error> {
        if self.session.is_some() {
            return Err(Error::AlreadyLive);
        }
        let session = LiveSession(super::identity().map_err(|_| Error::IdentityExhausted)?);
        self.session = Some(session);
        self.head = start_frame;
        Ok(session)
    }

    /// Detach only the matching session. Its clips and duck envelope must not
    /// carry into the next session. Does not stop any external playback.
    pub fn end_live(&mut self, session: LiveSession) -> Result<(), Error> {
        self.interrupt(session)?;
        self.envelope = Envelope::unity();
        self.session = None;
        Ok(())
    }

    /// Synchronously clear all clips on the matching live attachment. The duck
    /// releases from the next sample; keep rendering the clock if the session
    /// stays live through a receiver outage.
    ///
    /// Repeating the call with no clips succeeds without restarting recovery.
    /// A call after a new admission clears that clip too. There is no event ID:
    /// the caller must discard obsolete deferred interruptions before dispatch.
    pub fn interrupt(&mut self, session: LiveSession) -> Result<(), Error> {
        self.check_live(session)?;
        for slot in &mut self.slots {
            slot.playing = None;
            slot.pcm.clear();
        }
        Ok(())
    }

    /// Admit already-authorized local PCM starting at the next render frame.
    /// Duck is the programme multiplier, between 0 (silent) and 1 (unchanged).
    /// Overlap uses the minimum multiplier, not a product of multipliers.
    pub fn announce(
        &mut self,
        session: LiveSession,
        duck: f32,
        pcm: &[f32],
    ) -> Result<Announcement, Error> {
        self.check_live(session)?;
        if !(0.0..=1.0).contains(&duck) {
            return Err(Error::InvalidGain);
        }
        let channels = self.limits.channels.get();
        if pcm.is_empty()
            || pcm.len() / channels > self.limits.max_clip_frames.get()
            || pcm.len() / channels * channels != pcm.len()
        {
            return Err(Error::InvalidClip);
        }
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.playing.is_none())
            .ok_or(Error::Capacity)?;
        if pcm.iter().any(|x| !(-1.0..=1.0).contains(x)) {
            return Err(Error::InvalidClip);
        }
        let handle = Announcement(super::identity().map_err(|_| Error::IdentityExhausted)?);
        slot.pcm.extend_from_slice(pcm);
        slot.playing = Some(Playback {
            handle,
            duck,
            offset: 0,
            end: pcm.len(),
        });
        Ok(handle)
    }

    /// Drop only the specified clip at the next boundary. Stale operations
    /// fail without modifying state, including during slot or session reuse.
    pub fn cancel(&mut self, session: LiveSession, id: Announcement) -> Result<(), Error> {
        self.check_live(session)?;
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.playing.as_ref().is_some_and(|clip| clip.handle == id))
            .ok_or(Error::StaleAnnouncement)?;
        slot.playing = None;
        slot.pcm.clear();
        Ok(())
    }

    /// Drop invalidated queued PCM exactly as on cancellation. Failures before
    /// admission should not call `announce` and never affect the live bus.
    pub fn source_failed(&mut self, session: LiveSession, id: Announcement) -> Result<(), Error> {
        self.cancel(session, id)
    }

    /// Apply duck to the supplied live contribution and add active clip PCM.
    /// PCM is finite interleaved `f32`; output preserves floating-point headroom
    /// (limit once downstream, after all contributions). Invalid ranges leave
    /// both state and PCM untouched. Call even on silence or during device loss.
    pub fn mix(
        &mut self,
        session: LiveSession,
        frames: Range<u64>,
        pcm: &mut [f32],
    ) -> Result<(), Error> {
        self.mix_with_mute(session, frames, pcm).map(|_| ())
    }

    /// Within a block, clips can only end: after the initial attack completes,
    /// the target can only rise. There is at most one contiguous zero span.
    pub(crate) fn mix_with_mute(
        &mut self,
        session: LiveSession,
        frames: Range<u64>,
        pcm: &mut [f32],
    ) -> Result<Option<Range<u64>>, Error> {
        self.check_live(session)?;
        let channels = self.limits.channels.get();
        let frame_count = pcm.len() / channels;
        if frame_count == 0
            || frame_count > self.limits.max_block_frames.get()
            || frame_count * channels != pcm.len()
            || frames.end.checked_sub(frames.start) != Some(frame_count as u64)
        {
            return Err(Error::InvalidBlock);
        }
        if frames.start != self.head {
            return Err(Error::UnexpectedFrame);
        }
        let mut remaining = pcm;
        let mut cursor = frames.start;
        let mut muted: Option<Range<u64>> = None;
        while !remaining.is_empty() {
            // Each span ends at the next clip boundary or the end of this
            // render block. Retarget only on a change to the deepest duck.
            let mut target = 1.0_f32;
            let mut span = remaining.len();
            for slot in &self.slots {
                if let Some(clip) = &slot.playing {
                    target = target.min(clip.duck);
                    span = span.min(clip.end - clip.offset);
                }
            }
            self.envelope.retarget(target, &self.limits);
            let (block, tail) = remaining.split_at_mut(span);
            self.envelope.apply(channels, block, |span| {
                let start = cursor + span.start as u64;
                let end = cursor + span.end as u64;
                let zero = muted.get_or_insert(start..start);
                debug_assert_eq!(zero.end, start);
                zero.end = end;
            });
            for slot in &mut self.slots {
                if let Some(clip) = &mut slot.playing {
                    let end = clip.offset + span;
                    for (out, &sample) in block.iter_mut().zip(&slot.pcm[clip.offset..end]) {
                        *out += sample;
                    }
                    clip.offset = end;
                    if end == clip.end {
                        slot.playing = None;
                        slot.pcm.clear();
                    }
                }
            }
            cursor += (span / channels) as u64;
            remaining = tail;
        }
        self.head = frames.end;
        Ok(muted)
    }

    fn check_live(&self, session: LiveSession) -> Result<(), Error> {
        if self.session == Some(session) {
            Ok(())
        } else {
            Err(Error::StaleSession)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Envelope;

    #[test]
    fn long_duck_attack_mutes_only_at_its_final_step() {
        let steps = 1 << 25;
        let mut envelope = Envelope {
            from: 1.0,
            current: 1.0 / (1 << 24) as f32,
            target: 0.0,
            elapsed: steps - 2,
            steps,
        };
        let mut pcm = [1.0; 2];
        let mut muted = Vec::new();
        envelope.apply(1, &mut pcm, |span| muted.push(span));
        assert_eq!(pcm, [1.0 / steps as f32, 0.0]);
        assert_eq!(muted, vec![1..2]);
    }

    #[test]
    fn tiny_duck_release_rounds_the_gain_not_the_slope() {
        let target = f32::from_bits(3);
        let mut envelope = Envelope {
            from: 0.0,
            current: 0.0,
            target,
            elapsed: 0,
            steps: 8,
        };
        let mut pcm = [1.0; 8];
        let mut muted = Vec::new();
        envelope.apply(1, &mut pcm, |span| muted.push(span));
        assert_eq!(pcm.map(f32::to_bits), [0, 1, 1, 2, 2, 2, 3, 3]);
        assert_eq!(muted, vec![0..1]);
    }
}
