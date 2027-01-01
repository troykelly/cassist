//! Sample-clock sleep transitions for one session contribution, before bus mix.
//!
//! The caller serializes control and render calls at block boundaries. This
//! stage neither fetches media nor owns a sink, graph, clock or playback task.

use crate::identity;
use std::{
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    IdentityExhausted,
    InvalidConfig,
    InvalidDeadline,
    InvalidBlock,
    WrongOwner,
    StaleTimer,
    SessionEnded,
}

fn new_identity() -> Result<u64, Error> {
    identity().map_err(|_| Error::IdentityExhausted)
}

/// Process-unique identity of an authorized session lifetime; not a user ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionId(u64);

impl SessionId {
    /// Mint once per new session, not on a seek, pause or receiver reconnect.
    pub fn new() -> Result<Self, Error> {
        Ok(Self(new_identity()?))
    }
}

/// Process-unique timer generation. Control commands must carry this ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerId(u64);

impl TimerId {
    /// The process-local generation. Not a credential or a stable name.
    pub(crate) fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn from_wire(id: u64) -> Self {
        Self(id)
    }
}

/// Identity for PCM from an approved local input, scoped to its session.
///
/// The engine control layer must establish local provenance, rights and access
/// before minting this capability. This type does not perform those checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalAmbience {
    owner: SessionId,
    id: u64,
}

impl LocalAmbience {
    pub fn from_approved_input(owner: SessionId) -> Result<Self, Error> {
        Ok(Self {
            owner,
            id: new_identity()?,
        })
    }

    /// Borrow one aligned block of decoded interleaved PCM in the bus format.
    pub fn block(self, start_frame: u64, samples: &[f32]) -> AmbienceBlock<'_> {
        AmbienceBlock {
            source: self,
            start_frame,
            samples,
        }
    }
}

#[derive(Clone, Copy)]
pub struct AmbienceBlock<'a> {
    source: LocalAmbience,
    start_frame: u64,
    samples: &'a [f32],
}

/// A render milestone, not a command to tear down a shared graph or sink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    owner: SessionId,
    timer: TimerId,
    frame: u64,
}

impl Completion {
    pub fn owner(self) -> SessionId {
        self.owner
    }

    pub fn timer(self) -> TimerId {
        self.timer
    }

    /// First frame at silence, possibly the exclusive end of the render block.
    pub fn frame(self) -> u64 {
        self.frame
    }
}

#[derive(Clone, Copy)]
struct Plan {
    id: TimerId,
    start: u64,
    end: u64,
    scale: f64,
    ambience: Option<LocalAmbience>,
}

impl Plan {
    fn levels(self, frame: u64) -> Levels {
        let fraction = (frame.min(self.end).saturating_sub(self.start)) as f64 * self.scale;
        Levels {
            primary: if frame >= self.end {
                0.0
            } else {
                (1.0 - fraction) as f32
            },
            ambience: if self.ambience.is_some() {
                if frame >= self.end {
                    1.0
                } else {
                    fraction as f32
                }
            } else {
                0.0
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Levels {
    primary: f32,
    ambience: f32,
}

impl Levels {
    const UNITY: Self = Self {
        primary: 1.0,
        ambience: 0.0,
    };
}

#[derive(Clone, Copy)]
struct Recovery {
    start: u64,
    end: u64,
    scale: f64,
    from: Levels,
    ambience: Option<LocalAmbience>,
}

impl Recovery {
    fn levels(self, frame: u64) -> Levels {
        let fraction = ((frame - self.start) as f64 * self.scale) as f32;
        Levels {
            primary: self.from.primary + (1.0 - self.from.primary) * fraction,
            ambience: if self.ambience.is_some() {
                self.from.ambience * (1.0 - fraction)
            } else {
                0.0
            },
        }
    }
}

/// Constant-state, allocation-free timer stage over a contiguous sample domain.
/// Only the buffer belonging to `owner` may be passed to this stage.
pub struct SleepTimer {
    owner: SessionId,
    head: u64,
    max_fade_frames: NonZeroU32,
    channels: NonZeroUsize,
    max_block_frames: NonZeroUsize,
    recovery_frames: NonZeroU32,
    plan: Option<Plan>,
    recovery: Option<Recovery>,
    ended: bool,
    completion: Option<Completion>,
}

impl SleepTimer {
    pub(crate) fn transparent(&self) -> bool {
        !self.ended && self.plan.is_none() && self.recovery.is_none()
    }

    pub fn new(
        owner: SessionId,
        start_frame: u64,
        max_fade_frames: NonZeroU32,
        channels: NonZeroUsize,
        max_block_frames: NonZeroUsize,
        recovery_frames: NonZeroU32,
    ) -> Result<Self, Error> {
        if max_block_frames.get().checked_mul(channels.get()).is_none()
            || recovery_frames > max_fade_frames
        {
            return Err(Error::InvalidConfig);
        }
        Ok(Self {
            owner,
            head: start_frame,
            max_fade_frames,
            channels,
            max_block_frames,
            recovery_frames,
            plan: None,
            recovery: None,
            ended: false,
            completion: None,
        })
    }

    /// Interrupt and bind a new contribution at the existing render frontier.
    /// Use a fresh session lifetime. Rebinding the current owner is a no-op.
    pub fn bind(&mut self, owner: SessionId) {
        if self.owner != owner {
            self.owner = owner;
            self.plan = None;
            self.recovery = None;
            self.ended = false;
            self.completion = None;
        }
    }

    /// Start or replace a timer. `deadline` is the first frame of silence or
    /// full ambience; the fade occupies `[deadline - fade_frames, deadline)`.
    /// Replacement first restores the base contribution; the new fade must
    /// start at or after the end of that recovery. Errors change no state.
    pub fn schedule(
        &mut self,
        owner: SessionId,
        deadline: u64,
        fade_frames: NonZeroU32,
        ambience: Option<LocalAmbience>,
    ) -> Result<TimerId, Error> {
        self.check_owner(owner)?;
        if ambience.is_some_and(|source| source.owner != owner) {
            return Err(Error::WrongOwner);
        }
        let fade = u64::from(fade_frames.get());
        let recovery = self.recovery_from_current()?;
        let earliest = recovery.map_or(self.head, |r| r.end);
        let start = deadline
            .checked_sub(fade)
            .filter(|&start| start >= earliest)
            .ok_or(Error::InvalidDeadline)?;
        if fade_frames > self.max_fade_frames {
            return Err(Error::InvalidDeadline);
        }
        let id = TimerId(new_identity()?);
        self.plan = Some(Plan {
            id,
            start,
            end: deadline,
            scale: 1.0 / fade as f64,
            ambience,
        });
        self.recovery = recovery;
        Ok(id)
    }

    /// Cancel a pending or running timer, or resume from a successful crossfade.
    /// A session that reached silence already ended and cannot be resumed here.
    pub fn cancel(&mut self, owner: SessionId, timer: TimerId) -> Result<(), Error> {
        self.check_owner(owner)?;
        if self.plan.map(|p| p.id) != Some(timer) {
            return Err(Error::StaleTimer);
        }
        self.recovery = self.recovery_from_current()?;
        self.plan = None;
        Ok(())
    }

    fn check_owner(&self, owner: SessionId) -> Result<(), Error> {
        if self.owner != owner {
            Err(Error::WrongOwner)
        } else if self.ended {
            Err(Error::SessionEnded)
        } else {
            Ok(())
        }
    }

    fn recovery_from_current(&self) -> Result<Option<Recovery>, Error> {
        if let Some(recovery) = self.recovery {
            return Ok(Some(recovery));
        }
        let Some(plan) = self.plan else {
            return Ok(None);
        };
        let from = plan.levels(self.head);
        if from == Levels::UNITY {
            return Ok(None);
        }
        let frames = u64::from(self.recovery_frames.get());
        let end = self
            .head
            .checked_add(frames)
            .ok_or(Error::InvalidDeadline)?;
        Ok(Some(Recovery {
            start: self.head,
            end,
            scale: 1.0 / frames as f64,
            from,
            ambience: plan.ambience,
        }))
    }

    /// Claim an emitted completion once, if the same session still owns this
    /// stage. The dispatcher must compare ownership and stop that session in
    /// one serialized transaction, never stop the current sink by address.
    pub fn completion_is_current(&mut self, completion: Completion) -> bool {
        if self.completion == Some(completion) {
            self.completion = None;
            true
        } else {
            false
        }
    }

    /// The consumed primary prefix and first gain-eligible frame. Programme
    /// time and source time intentionally diverge at full ambience. Recovery
    /// begins at the existing gain, so its first frame may consume silent PCM.
    pub(crate) fn primary_window(&self, range: &Range<u64>) -> Range<u64> {
        let end = self
            .plan
            .map_or(range.end, |plan| range.end.min(plan.end.max(range.start)));
        let start = self.recovery.map_or(range.start, |recovery| {
            if recovery.start == range.start && recovery.from.primary == 0.0 {
                (range.start + 1).min(end)
            } else {
                range.start
            }
        });
        start..end
    }

    /// Apply the envelope to exactly the next programme range. Inactive spans
    /// do not touch PCM. The caller continues this clock across source gaps and
    /// sink disconnects. Absent, stale or misaligned ambience is unavailable;
    /// once needed and unavailable it cannot rejoin this timer generation.
    pub fn render(
        &mut self,
        range: Range<u64>,
        contribution: &mut [f32],
        ambience: Option<AmbienceBlock<'_>>,
    ) -> Result<Option<Completion>, Error> {
        self.render_with_ambience(range, contribution, [ambience, None])
    }

    /// Allow separate old and new ambience sources when a recovery ends and
    /// the replacement fade begins in the same render block. Each source
    /// provides a full aligned block; only its relevant span is read.
    pub fn render_with_ambience(
        &mut self,
        range: Range<u64>,
        contribution: &mut [f32],
        ambience: [Option<AmbienceBlock<'_>>; 2],
    ) -> Result<Option<Completion>, Error> {
        let Ok(frames) = usize::try_from(range.end.saturating_sub(range.start)) else {
            return Err(Error::InvalidBlock);
        };
        let channels = self.channels.get();
        if range.start != self.head
            || frames == 0
            || frames > self.max_block_frames.get()
            || frames * channels != contribution.len()
        {
            return Err(Error::InvalidBlock);
        }
        self.head = range.end;
        if self.ended {
            contribution.fill(0.0);
            return Ok(None);
        }
        let sample_count = contribution.len();
        let lookup = |source: Option<LocalAmbience>| -> Option<&[f32]> {
            let source = source?;
            ambience
                .iter()
                .flatten()
                .find(|b| {
                    b.source == source
                        && b.start_frame == range.start
                        && b.samples.len() == sample_count
                })
                .map(|b| b.samples)
        };
        if let Some(mut recovery) = self.recovery {
            let end = range.end.min(recovery.end);
            let local = lookup(recovery.ambience);
            if local.is_none() {
                recovery.ambience = None;
            }
            apply(
                &range,
                range.start..end,
                channels,
                contribution,
                local,
                |frame| recovery.levels(frame),
            );
            self.recovery = (range.end < recovery.end).then_some(recovery);
        }
        let Some(mut plan) = self.plan.filter(|plan| plan.start < range.end) else {
            return Ok(None);
        };
        let local = lookup(plan.ambience);
        // At fade start the ambience gain is exactly zero: only latch loss
        // once a frame needs it. The primary path still uses the original ramp.
        if local.is_none() && range.end - 1 > plan.start {
            plan.ambience = None;
            self.plan = Some(plan);
        }
        let start = range.start.max(plan.start);
        if start < plan.end {
            apply(
                &range,
                start..range.end.min(plan.end),
                channels,
                contribution,
                local,
                |frame| plan.levels(frame),
            );
        }
        if range.end < plan.end {
            return Ok(None);
        }
        let tail = ((range.start.max(plan.end) - range.start) as usize) * channels;
        if plan.ambience.is_some() {
            if let Some(local) = local {
                contribution[tail..].copy_from_slice(&local[tail..]);
            }
            return Ok(None);
        }
        contribution[tail..].fill(0.0);
        self.ended = true;
        self.plan = None;
        let event = Completion {
            owner: self.owner,
            timer: plan.id,
            frame: range.start.max(plan.end),
        };
        self.completion = Some(event);
        Ok(Some(event))
    }
}

fn apply(
    block: &Range<u64>,
    frames: Range<u64>,
    channels: usize,
    pcm: &mut [f32],
    local: Option<&[f32]>,
    levels: impl Fn(u64) -> Levels,
) {
    let first = (frames.start - block.start) as usize * channels;
    let last = (frames.end - block.start) as usize * channels;
    for (i, samples) in pcm[first..last].chunks_exact_mut(channels).enumerate() {
        let gains = levels(frames.start + i as u64);
        if gains.primary == 0.0 {
            samples.fill(0.0);
        } else if gains.primary != 1.0 {
            for sample in samples.iter_mut() {
                *sample *= gains.primary;
            }
        }
        if gains.ambience != 0.0 {
            if let Some(local) = local {
                let at = first + i * channels;
                for (out, &ambience) in samples.iter_mut().zip(&local[at..at + channels]) {
                    *out += ambience * gains.ambience;
                }
            }
        }
    }
}
