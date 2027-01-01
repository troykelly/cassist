//! Serialized owner of one programme, sleep envelope and announcement deck.
//!
//! This PCM boundary neither fetches nor sends media. Tokens fence stale work,
//! not authorization; an adapter authorizes and chooses an owner before calling.

pub mod output;
pub mod reservation;

use std::{
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
};

pub use crate::sleep_timer::SessionId;
use crate::{
    announcement::{self, Announcement, LiveSession, Mixer},
    sleep_timer::{self, AmbienceBlock, LocalAmbience, SleepTimer, TimerId},
    Checkpoint, Cohort, Config, ContentEpoch, Input, Primary, Programme, Tracking,
};

pub struct Limits {
    pub programme: Config,
    pub max_fade_frames: NonZeroU32,
    pub recovery_frames: NonZeroU32,
    pub max_announcements: NonZeroUsize,
    pub max_clip_frames: NonZeroUsize,
    pub attack_frames: NonZeroU32,
    pub release_frames: NonZeroU32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    WrongOwner,
    NotLive,
    Ended,
    Programme(crate::Error),
    Timer(sleep_timer::Error),
    Announcement(announcement::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// All remaining frames through the timer boundary have common evidence.
    TimerPresented,
    /// The timer reached silence without a usable cohort to confirm the tail.
    TimerUnconfirmed,
    /// An authorized stop abandoned any remaining render and presentation work.
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Live,
    Draining { through: u64 },
    Ended(End),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rendered {
    /// Only this prefix of the offered output is publishable. The unused tail
    /// is zeroed, not part of the programme timeline, and must not be sent.
    pub frames: Range<u64>,
    /// Input source frames consumed, not frames presented or eligible for
    /// attribution. May be zero during fully substituted ambience or a gap.
    pub primary_frames: u64,
}

pub struct Session {
    id: SessionId,
    programme: Programme,
    channels: usize,
    timer: Option<SleepTimer>,
    deck: Mixer,
    attachment: LiveSession,
    state: State,
}

impl Session {
    /// Start a fresh, authorized session (possibly announcement-only). This
    /// does not attach to or replace any external bus, decoder, or transport.
    pub fn new(limits: Limits, start_frame: u64) -> Result<Self, Error> {
        let id = SessionId::new().map_err(Error::Timer)?;
        let channels = limits.programme.channels;
        let max_block_frames = limits.programme.max_block_frames;
        let timer = SleepTimer::new(
            id,
            start_frame,
            limits.max_fade_frames,
            channels,
            max_block_frames,
            limits.recovery_frames,
        )
        .map_err(Error::Timer)?;
        let programme = Programme::new(limits.programme, start_frame).map_err(Error::Programme)?;
        let mut deck = Mixer::new(announcement::Limits {
            channels,
            max_block_frames,
            max_announcements: limits.max_announcements,
            max_clip_frames: limits.max_clip_frames,
            attack_frames: limits.attack_frames,
            release_frames: limits.release_frames,
        })
        .map_err(Error::Announcement)?;
        let attachment = deck.begin_live(start_frame).map_err(Error::Announcement)?;
        Ok(Self {
            id,
            programme,
            channels: channels.get(),
            timer: Some(timer),
            deck,
            attachment,
            state: State::Live,
        })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn sample_rate(&self) -> NonZeroU32 {
        self.programme.sample_rate()
    }

    pub fn head(&self) -> u64 {
        self.programme.head()
    }

    /// No fade and no recovery. An ordinary play can keep this session.
    /// Only the Linux local player calls this. That module is itself
    /// `cfg(target_os = "linux")`.
    #[cfg(target_os = "linux")]
    pub(crate) fn timer_transparent(&self) -> bool {
        self.timer.as_ref().is_some_and(SleepTimer::transparent)
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn tracking(&self) -> Tracking {
        self.programme.tracking()
    }

    pub fn presented_through(&self) -> Option<u64> {
        self.programme.presented_through()
    }

    pub fn checkpoint(&self) -> Option<Checkpoint> {
        self.programme.checkpoint()
    }

    fn check_owner(&self, owner: SessionId) -> Result<(), Error> {
        if self.id != owner {
            Err(Error::WrongOwner)
        } else if matches!(self.state, State::Ended(_)) {
            Err(Error::Ended)
        } else {
            Ok(())
        }
    }

    fn check_live(&self, owner: SessionId) -> Result<(), Error> {
        self.check_owner(owner)?;
        if self.state != State::Live {
            return Err(Error::NotLive);
        }
        Ok(())
    }

    pub fn select(&mut self, owner: SessionId, source_frame: u64) -> Result<ContentEpoch, Error> {
        self.check_live(owner)?;
        self.programme
            .select(source_frame)
            .map_err(Error::Programme)
    }

    pub fn arm(&mut self, owner: SessionId, receivers: NonZeroUsize) -> Result<Cohort, Error> {
        self.check_live(owner)?;
        self.programme.arm(receivers).map_err(Error::Programme)
    }

    /// Only actual contiguous presentation from the eligible roster can be
    /// reported here. Sending, enqueuing and position estimates are not evidence.
    pub fn presented(
        &mut self,
        owner: SessionId,
        cohort: Cohort,
        receiver: usize,
        frames: Range<u64>,
    ) -> Result<(), Error> {
        self.check_owner(owner)?;
        self.programme
            .presented(cohort, receiver, frames)
            .map_err(Error::Programme)?;
        if let State::Draining { through } = self.state {
            if self.programme.presented_through() == Some(through) {
                self.finish(End::TimerPresented);
            }
        }
        Ok(())
    }

    /// Device loss / continuity break: fence the cohort before dropping clips.
    /// The clock stays live unless a timer is already draining.
    pub fn suspend(&mut self, owner: SessionId, cohort: Cohort) -> Result<(), Error> {
        self.check_owner(owner)?;
        self.programme.suspend(cohort).map_err(Error::Programme)?;
        if matches!(self.state, State::Draining { .. }) {
            self.finish(End::TimerUnconfirmed);
        } else {
            self.deck
                .interrupt(self.attachment)
                .map_err(Error::Announcement)?;
        }
        Ok(())
    }

    pub fn schedule(
        &mut self,
        owner: SessionId,
        deadline: u64,
        fade_frames: NonZeroU32,
        ambience: Option<LocalAmbience>,
    ) -> Result<TimerId, Error> {
        self.check_live(owner)?;
        self.timer
            .as_mut()
            .expect("live timer")
            .schedule(owner, deadline, fade_frames, ambience)
            .map_err(Error::Timer)
    }

    pub fn cancel_timer(&mut self, owner: SessionId, timer: TimerId) -> Result<(), Error> {
        self.check_live(owner)?;
        self.timer
            .as_mut()
            .expect("live timer")
            .cancel(owner, timer)
            .map_err(Error::Timer)
    }

    pub fn announce(
        &mut self,
        owner: SessionId,
        duck: f32,
        pcm: &[f32],
    ) -> Result<Announcement, Error> {
        self.check_live(owner)?;
        self.deck
            .announce(self.attachment, duck, pcm)
            .map_err(Error::Announcement)
    }

    pub fn cancel_announcement(
        &mut self,
        owner: SessionId,
        clip: Announcement,
    ) -> Result<(), Error> {
        self.check_live(owner)?;
        self.deck
            .cancel(self.attachment, clip)
            .map_err(Error::Announcement)
    }

    pub fn announcement_source_failed(
        &mut self,
        owner: SessionId,
        clip: Announcement,
    ) -> Result<(), Error> {
        self.cancel_announcement(owner, clip)
    }

    pub fn interrupt_announcements(&mut self, owner: SessionId) -> Result<(), Error> {
        self.check_live(owner)?;
        self.deck
            .interrupt(self.attachment)
            .map_err(Error::Announcement)
    }

    /// End the current owner immediately. Retains the last confirmed checkpoint;
    /// preallocated memory is released when the dispatcher drops this session.
    pub fn stop(&mut self, owner: SessionId) -> Result<(), Error> {
        self.check_owner(owner)?;
        if self.state == State::Live {
            self.close_ingress();
        }
        self.finish(End::Stopped);
        Ok(())
    }

    /// An adapter's bounded drain budget expired. No missing presentation is
    /// invented. A delayed timeout cannot affect a live or replacement owner.
    pub fn abandon_drain(&mut self, owner: SessionId) -> Result<(), Error> {
        self.check_owner(owner)?;
        if !matches!(self.state, State::Draining { .. }) {
            return Err(Error::NotLive);
        }
        self.finish(End::TimerUnconfirmed);
        Ok(())
    }

    fn close_ingress(&mut self) {
        self.timer = None;
        self.deck
            .end_live(self.attachment)
            .expect("live attachment");
    }

    fn finish(&mut self, reason: End) {
        self.programme.stop_tracking(Tracking::Inactive);
        self.state = State::Ended(reason);
    }

    /// Render the next bounded block. `None` primary represents idle, paused
    /// or unavailable content. Ambience blocks align with the *offered* range,
    /// even if a timer truncates the result. Mix/send only `Rendered::frames`.
    pub fn render(
        &mut self,
        owner: SessionId,
        input: Option<Input<'_>>,
        ambience: [Option<AmbienceBlock<'_>>; 2],
        output: &mut [f32],
    ) -> Result<Rendered, Error> {
        self.check_live(owner)?;
        let range = self
            .programme
            .block_range(output.len())
            .map_err(Error::Programme)?;
        let timer = self.timer.as_mut().expect("live timer");
        let window = timer.primary_window(&range);
        let consumed = window.end - range.start;
        let mapping = self
            .programme
            .prepare_input(input.as_ref(), output.len(), consumed)
            .map_err(Error::Programme)?;
        Programme::copy_input(input, output, (consumed as usize) * self.channels);
        // Both stages share the Programme's format/head by construction and
        // advance only here. All external errors were checked before mutation.
        let completion = timer
            .render_with_ambience(range.clone(), output, ambience)
            .expect("programme and timer have the same valid block");
        let end = completion.map_or(range.end, |event| event.frame());
        let published = range.start..end;
        if !published.is_empty() {
            let samples = ((published.end - published.start) as usize) * self.channels;
            let muted = self
                .deck
                .mix_with_mute(self.attachment, published.clone(), &mut output[..samples])
                .expect("live attachment and programme have the same valid prefix");
            let primary = mapping
                .filter(|_| !window.is_empty())
                .map(|mapping| Primary {
                    mapping,
                    window,
                    muted: muted.unwrap_or(end..end),
                });
            self.programme.record_block(published.clone(), primary);
            self.programme.head = end;
        }
        if let Some(completion) = completion {
            // Claim and close this exact owner synchronously. No delayed
            // completion handler can address the next session by sink ID.
            let claimed = timer.completion_is_current(completion);
            debug_assert!(claimed);
            self.close_ingress();
            if self.programme.presented_through() == Some(end) {
                self.finish(End::TimerPresented);
            } else if self.programme.tracking() == Tracking::Active
                && self
                    .programme
                    .active
                    .as_ref()
                    .is_some_and(|active| active.origin < end)
            {
                self.state = State::Draining { through: end };
            } else {
                self.finish(End::TimerUnconfirmed);
            }
        }
        Ok(Rendered {
            frames: published,
            primary_frames: if mapping.is_some() { consumed } else { 0 },
        })
    }
}
