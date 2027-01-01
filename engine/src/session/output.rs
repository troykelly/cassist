//! In-process binding of a session contribution to shared packed PCM fan-out.

use super::{End, Limits, Rendered, Session, SessionId, State};
use crate::{
    announcement::Announcement,
    fanout::{self, Fanout, Producer, Profile, PublishStats, Read, Scope, Subscription},
    processing::Format,
    sleep_timer::{AmbienceBlock, LocalAmbience, TimerId},
    Checkpoint, Cohort, ContentEpoch, Input, Tracking,
};
use std::{
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
};

pub struct OutputLimits {
    pub scope: Scope,
    pub history_blocks: NonZeroUsize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    WrongOwner,
    UnexpectedFrame,
    StaleEndpoint,
    NoCohort,
    Undelivered,
    Config,
    Session(super::Error),
    Fanout(fanout::Error),
}

/// Process-local handle to one incarnation of a receiver in this roster.
/// The authenticated adapter, not a remote client, selects the handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    cohort: Cohort,
    slot: usize,
    incarnation: u64,
}

struct Receiver {
    profile: Profile,
    subscription: Option<Subscription>,
    offered_through: u64,
    incarnation: u64,
    failed: bool,
    claimed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct OutputBlock {
    pub rendered: Rendered,
    pub published: PublishStats,
}

/// One serialized owner. A fixed, authorized roster shares one mix. Replacing
/// its authorization/domain/format requires a new instance, never relabeling
/// queued samples. Neither receiver timestamps nor wall time enter render.
pub struct SessionOutput {
    session: Session,
    fanout: Fanout,
    producer: Producer,
    scope: Scope,
    receivers: Vec<Receiver>,
    roster: Cohort,
    roster_start: u64,
    channels: usize,
    revoked: bool,
}

impl SessionOutput {
    /// `receivers` is a nonempty list of resolved receiver profiles in stable
    /// slot order, including duplicates for readers sharing an encoding. The
    /// caller must authorize these identities and scope before construction.
    pub fn new(
        mut limits: Limits,
        output: OutputLimits,
        start: u64,
        receivers: &[Profile],
    ) -> Result<Self, Error> {
        let count = NonZeroUsize::new(receivers.len())
            .filter(|count| {
                *count <= limits.programme.max_receivers && count.get() <= fanout::MAX_SUBSCRIBERS
            })
            .ok_or(Error::Config)?;
        let channels = limits.programme.channels.get();
        let format = Format {
            rate: limits.programme.sample_rate,
            channels: channels.try_into().map_err(|_| Error::Config)?,
        };
        let mut profiles = Vec::new();
        profiles
            .try_reserve_exact(count.get().min(fanout::MAX_PROFILES))
            .map_err(|_| Error::Config)?;
        for &profile in receivers {
            if !profiles.contains(&profile) {
                if profiles.len() == fanout::MAX_PROFILES {
                    return Err(Error::Config);
                }
                profiles.push(profile);
            }
        }
        let mut fanout = Fanout::new(
            fanout::Config {
                scope: output.scope,
                format,
                max_frames: limits.programme.max_block_frames.get(),
                history_blocks: output.history_blocks.get(),
                max_subscribers: count.get(),
            },
            start,
            &profiles,
        )
        .map_err(Error::Fanout)?;
        let producer = fanout.producer();
        let mut roster = Vec::new();
        roster
            .try_reserve_exact(count.get())
            .map_err(|_| Error::Config)?;
        for &profile in receivers {
            let subscription = fanout.join(output.scope, profile).map_err(Error::Fanout)?;
            roster.push(Receiver {
                profile,
                subscription: Some(subscription),
                offered_through: start,
                incarnation: 0,
                failed: false,
                claimed: false,
            });
        }
        limits.programme.max_receivers = count;
        let mut session = Session::new(limits, start).map_err(Error::Session)?;
        let cohort = session.arm(session.id(), count).map_err(Error::Session)?;
        Ok(Self {
            session,
            fanout,
            producer,
            scope: output.scope,
            receivers: roster,
            roster: cohort,
            roster_start: start,
            channels,
            revoked: false,
        })
    }

    pub fn id(&self) -> SessionId {
        self.session.id()
    }
    pub fn head(&self) -> u64 {
        self.session.head()
    }
    pub fn state(&self) -> State {
        self.session.state()
    }
    pub fn tracking(&self) -> Tracking {
        self.session.tracking()
    }
    pub fn checkpoint(&self) -> Option<Checkpoint> {
        self.session.checkpoint()
    }
    pub fn subscribers(&self) -> usize {
        self.fanout.subscribers()
    }
    pub fn payload_capacity_bytes(&self) -> usize {
        self.fanout.payload_capacity_bytes()
    }

    pub fn endpoint(&self, slot: usize) -> Option<Endpoint> {
        self.receivers
            .get(slot)
            .filter(|reader| !reader.failed)
            .map(|reader| Endpoint {
                cohort: self.roster,
                slot,
                incarnation: reader.incarnation,
            })
    }

    fn check_owner(&self, owner: SessionId) -> Result<(), Error> {
        if self.id() != owner {
            return Err(Error::WrongOwner);
        }
        Ok(())
    }

    fn check_endpoint(&self, owner: SessionId, endpoint: Endpoint) -> Result<usize, Error> {
        self.check_owner(owner)?;
        if endpoint.cohort != self.roster
            || !self
                .receivers
                .get(endpoint.slot)
                .is_some_and(|reader| reader.incarnation == endpoint.incarnation)
        {
            return Err(Error::StaleEndpoint);
        }
        Ok(endpoint.slot)
    }

    pub fn select(&mut self, owner: SessionId, frame: u64) -> Result<ContentEpoch, Error> {
        self.session.select(owner, frame).map_err(Error::Session)
    }

    pub(crate) fn selection_basis(
        &self,
        owner: SessionId,
    ) -> Result<(&crate::Config, Option<ContentEpoch>), Error> {
        self.session.check_live(owner).map_err(Error::Session)?;
        let programme = &self.session.programme;
        Ok((
            &programme.config,
            programme.selection.as_ref().map(|s| s.epoch),
        ))
    }

    pub(crate) fn reservation_roster(&self, scope: Scope, profile: Profile) -> Option<Cohort> {
        // Reservations carry the original cohort, not a slot incarnation.
        // Only a full reset can make a rebound slot eligible again.
        (!self.revoked
            && self.scope == scope
            && matches!(self.receivers.as_slice(), [slot]
                if slot.profile == profile && slot.incarnation == 0
                    && !slot.failed && slot.subscription.is_some()))
        .then_some(self.roster)
    }

    pub(super) fn direct_first_block(&self) -> bool {
        self.head() == self.roster_start && self.direct_live()
    }

    pub(super) fn direct_live(&self) -> bool {
        self.state() == State::Live
            && self
                .session
                .timer
                .as_ref()
                .is_some_and(|timer| timer.transparent())
            && self.session.deck.transparent()
    }

    // Only the exclusive direct owner calls this after live/epoch/head checks.
    pub(super) fn install_seek(&mut self, frame: u64, epoch: ContentEpoch) {
        self.session.programme.install_selection(frame, epoch);
    }

    pub fn schedule(
        &mut self,
        owner: SessionId,
        deadline: u64,
        fade: NonZeroU32,
        input: Option<LocalAmbience>,
    ) -> Result<TimerId, Error> {
        self.session
            .schedule(owner, deadline, fade, input)
            .map_err(Error::Session)
    }

    pub fn cancel_timer(&mut self, owner: SessionId, timer: TimerId) -> Result<(), Error> {
        self.session
            .cancel_timer(owner, timer)
            .map_err(Error::Session)
    }

    pub fn announce(
        &mut self,
        owner: SessionId,
        duck: f32,
        pcm: &[f32],
    ) -> Result<Announcement, Error> {
        self.session
            .announce(owner, duck, pcm)
            .map_err(Error::Session)
    }

    pub fn cancel_announcement(
        &mut self,
        owner: SessionId,
        clip: Announcement,
    ) -> Result<(), Error> {
        self.session
            .cancel_announcement(owner, clip)
            .map_err(Error::Session)
    }

    pub fn announcement_source_failed(
        &mut self,
        owner: SessionId,
        clip: Announcement,
    ) -> Result<(), Error> {
        self.session
            .announcement_source_failed(owner, clip)
            .map_err(Error::Session)
    }

    pub fn interrupt_announcements(&mut self, owner: SessionId) -> Result<(), Error> {
        self.session
            .interrupt_announcements(owner)
            .map_err(Error::Session)
    }

    /// Owner and frame fence deferred render work; primary decoder work also
    /// carries the original content epoch. A consumed prefix is published once
    /// using this instance's original producer. Never pad the final prefix.
    pub fn render(
        &mut self,
        owner: SessionId,
        start: u64,
        input: Option<Input<'_>>,
        ambience: [Option<AmbienceBlock<'_>>; 2],
        pcm: &mut [f32],
    ) -> Result<OutputBlock, Error> {
        self.check_owner(owner)?;
        if start != self.head() {
            return Err(Error::UnexpectedFrame);
        }
        let rendered = self
            .session
            .render(owner, input, ambience, pcm)
            .map_err(Error::Session)?;
        let samples = ((rendered.frames.end - rendered.frames.start) as usize) * self.channels;
        let published = if samples == 0 {
            PublishStats::default()
        } else {
            match self.fanout.publish(self.producer, start, &pcm[..samples]) {
                Ok(stats) => stats,
                Err(error) => {
                    // Impossible with validated, exclusively owned configuration.
                    // Never retry an already-consumed range on a new binding.
                    let _ = self.session.stop(owner);
                    self.revoke_queues();
                    return Err(Error::Fanout(error));
                }
            }
        };
        if published.dropped_subscribers != 0 {
            self.lost_continuity(owner);
        }
        if self.state() != State::Live {
            if published.dropped_subscribers != 0 {
                self.revoke_queues();
            } else {
                // History can be exhausted even though the queue is healthy;
                // still let it drain, without accepting more evidence.
                self.fanout.finish();
            }
        }
        Ok(OutputBlock {
            rendered,
            published,
        })
    }

    fn lost_continuity(&mut self, owner: SessionId) {
        match self.state() {
            State::Live if self.tracking() == Tracking::Active => {
                self.session
                    .suspend(owner, self.roster)
                    .expect("active owned roster");
            }
            State::Live => {
                self.session
                    .interrupt_announcements(owner)
                    .expect("live owner");
            }
            State::Draining { .. } => {
                self.session.abandon_drain(owner).expect("draining owner");
                self.revoke_queues();
            }
            State::Ended(_) => (),
        }
    }

    /// Borrow one shared payload only when the adapter has bounded capacity.
    /// Read does not mean sent, received or presented. `Drained` is not evidence.
    pub fn next(&mut self, owner: SessionId, endpoint: Endpoint) -> Result<Read<'_>, Error> {
        self.read_slot(owner, endpoint, false)
    }

    /// Exclusively transfer this existing cursor before its first publication.
    pub(crate) fn claim_rtp(
        &mut self,
        owner: SessionId,
        endpoint: Endpoint,
        scope: Scope,
        profile: Profile,
    ) -> Result<(), Error> {
        let slot = self.check_endpoint(owner, endpoint)?;
        if self.revoked
            || self.state() != State::Live
            || self.head() != self.roster_start
            || self.scope != scope
            || self.fanout.rate().get() != 48_000
        {
            return Err(Error::Config);
        }
        let reader = &mut self.receivers[slot];
        if reader.claimed || reader.subscription.is_none() || reader.profile != profile {
            return Err(Error::Config);
        }
        reader.claimed = true;
        Ok(())
    }

    /// Install and claim just the retired RTP slot at the current head.
    /// No cohort re-arm: surviving queues may still contain pre-rejoin audio.
    pub(crate) fn rejoin_rtp(
        &mut self,
        owner: SessionId,
        failed: Endpoint,
        scope: Scope,
        profile: Profile,
    ) -> Result<Endpoint, Error> {
        let slot = self.check_endpoint(owner, failed)?;
        let reader = &self.receivers[slot];
        if self.revoked
            || self.state() != State::Live
            || self.tracking() == Tracking::Active
            || self.scope != scope
            || self.fanout.rate().get() != 48_000
            || reader.profile != profile
            || !reader.claimed
            || !reader.failed
            || reader.subscription.is_some()
        {
            return Err(Error::Config);
        }
        let incarnation = reader.incarnation.checked_add(1).ok_or(Error::Config)?;
        let head = self.head();
        let subscription = self.fanout.join(scope, profile).map_err(Error::Fanout)?;
        let reader = &mut self.receivers[slot];
        reader.subscription = Some(subscription);
        reader.offered_through = head;
        reader.incarnation = incarnation;
        reader.failed = false;
        Ok(Endpoint {
            incarnation,
            ..failed
        })
    }

    pub(crate) fn next_rtp(
        &mut self,
        owner: SessionId,
        endpoint: Endpoint,
    ) -> Result<Read<'_>, Error> {
        self.read_slot(owner, endpoint, true)
    }

    fn read_slot(
        &mut self,
        owner: SessionId,
        endpoint: Endpoint,
        claimed: bool,
    ) -> Result<Read<'_>, Error> {
        let slot = self.check_endpoint(owner, endpoint)?;
        if self.revoked {
            return Err(Error::Fanout(fanout::Error::Closed));
        }
        let reader = &mut self.receivers[slot];
        if reader.claimed != claimed {
            return Err(Error::StaleEndpoint);
        }
        let subscription = reader.subscription.ok_or(Error::StaleEndpoint)?;
        let read = self.fanout.next(subscription).map_err(Error::Fanout)?;
        match &read {
            Read::Block(payload) => reader.offered_through = payload.frames.end,
            Read::Drained => reader.subscription = None,
            _ => (),
        }
        Ok(read)
    }

    /// Call only with authenticated actual presentation. The offered frontier
    /// is just an upper bound, never enough to advance a checkpoint by itself.
    pub fn presented(
        &mut self,
        owner: SessionId,
        endpoint: Endpoint,
        frames: Range<u64>,
    ) -> Result<(), Error> {
        let slot = self.check_endpoint(owner, endpoint)?;
        if self.tracking() != Tracking::Active {
            return Err(Error::NoCohort);
        }
        if frames.end > self.receivers[slot].offered_through {
            return Err(Error::Undelivered);
        }
        self.session
            .presented(owner, self.roster, slot, frames)
            .map_err(Error::Session)
    }

    /// Adapter delivery failure or disconnect, even after its queue drained.
    /// A stale endpoint cannot suspend a replacement cohort.
    pub fn delivery_failed(&mut self, owner: SessionId, endpoint: Endpoint) -> Result<(), Error> {
        let slot = self.check_endpoint(owner, endpoint)?;
        if matches!(self.state(), State::Ended(_)) {
            if self.revoked {
                return Err(Error::Fanout(fanout::Error::Closed));
            }
            self.revoke_queues();
            return Ok(());
        }
        let receiver = &mut self.receivers[slot];
        if receiver.failed {
            return Err(Error::StaleEndpoint);
        }
        if let Some(subscription) = receiver.subscription {
            self.fanout
                .disconnect(subscription)
                .map_err(Error::Fanout)?;
        }
        receiver.subscription = None;
        receiver.failed = true;
        self.lost_continuity(owner);
        Ok(())
    }

    /// Reset all cursors and rotate the evidence roster at the common live head.
    /// First discard adapter copies/transport state. If unconfirmed source must
    /// be replayed, select the checkpoint before rendering the new roster.
    pub fn reset_receivers(&mut self, owner: SessionId) -> Result<(), Error> {
        self.check_owner(owner)?;
        if self.state() != State::Live {
            return Err(Error::Session(super::Error::NotLive));
        }
        self.lost_continuity(owner);
        let result = self.reinstall(owner);
        if result.is_err() {
            // A partially reinstalled roster is never visible (e.g. exhaustion
            // of process identities). Invalidate the output on any such failure.
            self.stop(owner).expect("live owner");
        }
        result
    }

    fn reinstall(&mut self, owner: SessionId) -> Result<(), Error> {
        let head = self.head();
        for reader in &mut self.receivers {
            if let Some(subscription) = reader.subscription.take() {
                self.fanout
                    .disconnect(subscription)
                    .map_err(Error::Fanout)?;
            }
            reader.subscription = Some(
                self.fanout
                    .join(self.scope, reader.profile)
                    .map_err(Error::Fanout)?,
            );
            reader.offered_through = head;
            reader.incarnation = 0;
            reader.failed = false;
            reader.claimed = false;
        }
        let count = NonZeroUsize::new(self.receivers.len()).expect("nonempty roster");
        self.roster = self.session.arm(owner, count).map_err(Error::Session)?;
        self.roster_start = head;
        Ok(())
    }

    /// The dispatcher's bounded drain budget expired. Discard adapter copies too.
    pub fn abandon_drain(&mut self, owner: SessionId) -> Result<(), Error> {
        self.check_owner(owner)?;
        if self.state() == State::Ended(End::TimerUnconfirmed) && !self.revoked {
            // Evidence history may have already failed closed while a healthy
            // queue was draining. The same timeout still owns that queue.
        } else {
            self.session.abandon_drain(owner).map_err(Error::Session)?;
        }
        self.revoke_queues();
        Ok(())
    }

    /// Explicit stop/revocation: never drain revoked data. The caller revokes
    /// independently owned transport and synchronously discards adapter copies.
    pub fn stop(&mut self, owner: SessionId) -> Result<(), Error> {
        self.check_owner(owner)?;
        if !matches!(self.state(), State::Ended(_)) {
            self.session.stop(owner).map_err(Error::Session)?;
        }
        self.revoke_queues();
        Ok(())
    }

    fn revoke_queues(&mut self) {
        self.revoked = true;
        self.fanout.cancel();
    }
}
