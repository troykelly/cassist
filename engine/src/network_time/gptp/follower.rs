// SPDX-License-Identifier: Apache-2.0
//! Follows the time that the neighbour passes on.
//!
//! There is only one neighbour, so there is nothing to choose: the grandmaster is the one that
//! it names. Its time counts only while it belongs to the network, see [`super::peer`].

use super::{
    super::{estimate::Mapping, message::Port, Source, State},
    line::{Fits, Line},
    message::{answer, answer_follow_up, Announce, Body, Message, PEER_BYTES},
    peer::{Link, Neighbour, Peer},
};
use crate::broadcast_clock::{Domain, Profile};

const SECOND: u64 = 1_000_000_000;
/// So many messages in a row may be missing, of the time and of the announcements.
const MISSED: u64 = 3;
/// A clock that is gone is held so long, and until its error is so many times the largest one.
const HOLD_MOST: u64 = 30 * SECOND;
const HOLD_ERRORS: u64 = 5;
/// Questions of the neighbour that are answered: so many at once, and one more after each of these
/// times. It asks once a second.
const ANSWERS: u64 = 8;
const ANSWER_EVERY: u64 = SECOND / 10;

/// From the exponent in a message, kept between 1/128 and 64 seconds.
fn interval(exponent: i8) -> u64 {
    match exponent.clamp(-7, 6) {
        exponent @ 0.. => SECOND << exponent,
        exponent => SECOND >> -exponent,
    }
}

fn expires(at: u64, every: u64) -> u64 {
    at.saturating_add(MISSED * every)
}

#[derive(Clone, Copy)]
pub(super) struct Settings {
    /// Locked only while the error is not larger than this, and twice as much after that.
    pub(super) max_error_ns: u64,
    /// By how much a time stamp can be wrong.
    pub(super) stamp_error_ns: u64,
    /// Further away than this, the neighbour does not take part. Usually 800 ns.
    pub(super) most_delay_ns: i64,
}

/// When a message came.
#[derive(Clone, Copy)]
pub(super) struct Arrival {
    /// By the clock of the time stamps, which can be that of the network card.
    pub(super) stamp: u64,
    /// The same moment in `RawTime`.
    pub(super) local: u64,
}

/// What can be told about this network, also without a lock. Milan asks for all of it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Status {
    pub link: Link,
    pub neighbour: Option<Neighbour>,
    /// The one that is named now, whether or not it is followed.
    pub announce: Option<Announce>,
    pub locks: u64,
    pub unlocks: u64,
}

pub(super) struct Follower {
    own: Port,
    settings: Settings,
    peer: Peer,
    /// With when it came last, and how often it comes.
    announce: Option<(Announce, u64, u64)>,
    /// The same for the time.
    heard: Option<(u64, u64)>,
    /// Source, sequence, arrival and interval of a Sync awaiting its FollowUp.
    sync: Option<(Port, u16, u64, u64)>,
    /// When the allowance for answers will be, or was, full again.
    answers_full: u64,
    /// The grandmaster whose time the line has. It stays while the time is held.
    followed: Option<[u8; 8]>,
    jumps: Option<u16>,
    line: Line,
    /// By how much the way to the neighbour can be wrong: it is measured there and back, and one
    /// of both can be the longer one.
    way: u64,
    generation: u64,
    locked: Option<(Source, u64)>,
    is_locked: bool,
    was_found: bool,
    locks: u64,
    unlocks: u64,
}

impl Follower {
    pub(super) fn new(own: Port, settings: Settings, sequence: u16) -> Self {
        Self {
            own,
            settings,
            peer: Peer::new(
                own,
                settings.most_delay_ns,
                settings.stamp_error_ns,
                sequence,
            ),
            announce: None,
            heard: None,
            sync: None,
            answers_full: 0,
            followed: None,
            jumps: None,
            line: Line::default(),
            way: 0,
            generation: 0,
            locked: None,
            is_locked: false,
            was_found: false,
            locks: 0,
            unlocks: 0,
        }
    }

    /// The next question to the neighbour, if it is time for it.
    pub(super) fn ask(
        &mut self,
        now: u64,
        ambiguous: impl FnMut(&[u8; PEER_BYTES]) -> bool,
    ) -> Option<[u8; PEER_BYTES]> {
        self.peer.ask_avoiding(now, ambiguous)
    }

    pub(super) fn ask_at(&self) -> u64 {
        self.peer.ask_at()
    }

    /// The cable or the card was away.
    pub(super) fn begin_link_anew(&mut self) {
        self.peer.begin_anew();
        self.announce = None;
        self.heard = None;
        self.sync = None;
    }

    /// Wake for the next freshness or holdover transition, even on a silent socket.
    pub(super) fn deadline(&self, now: u64) -> u64 {
        let announce = self.announce.map(|(_, at, every)| expires(at, every));
        let sync = self.heard.map(|(at, every)| expires(at, every));
        let hold = self.locked.map(|(_, at)| at.saturating_add(HOLD_MOST));
        announce
            .into_iter()
            .chain(sync)
            .chain(hold)
            .filter(|&at| at > now)
            .min()
            .unwrap_or(u64::MAX)
    }

    /// One of our own frames left at `stamp`, by the clock of the time stamps. If it was an
    /// answer, this is the message after it, to be sent at once.
    pub(super) fn sent(&mut self, frame: &[u8], stamp: u64) -> Option<[u8; PEER_BYTES]> {
        let sent = Message::read(frame)?;
        match sent.body {
            Body::Question => self.peer.sent(sent.sequence, stamp),
            Body::Answer { to, .. } => {
                let asked = Message { from: to, ..sent };
                return Some(answer_follow_up(self.own, &asked, stamp));
            }
            _ => {}
        }
        None
    }

    /// If it is a question, this is the answer, to be sent at once. `now` is not before any
    /// arrival that was named, and in `RawTime`.
    pub(super) fn receive(
        &mut self,
        bytes: &[u8],
        at: Arrival,
        now: u64,
    ) -> Option<[u8; PEER_BYTES]> {
        let message = Message::read(bytes)?;
        if message.domain != 0 || message.from.clock == self.own.clock {
            return None;
        }
        match message.body {
            Body::Question => {
                // Somebody can send any number of them, and each answer is two frames.
                let full = self.answers_full.max(now) + ANSWER_EVERY;
                if full > now + ANSWERS * ANSWER_EVERY {
                    return None;
                }
                self.answers_full = full;
                return Some(answer(self.own, &message, at.stamp));
            }
            Body::Answer { .. } | Body::AnswerFollowUp { .. } => {
                self.peer.receive(&message, at.stamp);
            }
            Body::Announce(announce) => {
                let every = interval(message.interval);
                if now < expires(at.local, every) {
                    self.announced(&message, announce, at.local, every);
                }
            }
            Body::Sync => {
                self.capable(message.from)?;
                self.announce?;
                self.sync = Some((
                    message.from,
                    message.sequence,
                    at.local,
                    interval(message.interval),
                ));
            }
            Body::FollowUp { time, jumps, .. } => {
                let neighbour = self.capable(message.from)?;
                let (_, _, heard, every) = self.sync.take_if(|(from, sequence, ..)| {
                    *from == message.from && *sequence == message.sequence
                })?;
                if now >= expires(heard, every) || at.local < heard {
                    return None;
                }
                let way = neighbour.delay_ns.max(0);
                let offset =
                    time + i128::from(message.correction) + i128::from(way) - i128::from(heard);
                let offset = i64::try_from(offset)
                    .ok()
                    .filter(|offset| offset.unsigned_abs() < 1 << 62)?;
                if self
                    .jumps
                    .replace(jumps)
                    .is_some_and(|before| before != jumps)
                {
                    // The grandmaster itself says that its time jumped.
                    self.begin_anew();
                }
                let fits = self.line.add(heard, offset, self.settings.stamp_error_ns);
                if fits == Fits::Jump {
                    self.next_generation();
                }
                if fits != Fits::No {
                    self.heard = Some((heard, every));
                    self.way = way as u64;
                }
            }
        }
        None
    }

    /// The neighbour, if this is from it and it belongs to the network.
    fn capable(&self, from: Port) -> Option<Neighbour> {
        let neighbour = self.peer.neighbour()?;
        (neighbour.is_capable && Peer::is_from(&neighbour, from)).then_some(neighbour)
    }

    fn announced(&mut self, message: &Message, announce: Announce, at: u64, every: u64) {
        if self.capable(message.from).is_none() || announce.steps >= 255 {
            return;
        }
        if self.announce.is_some_and(|(_, last, _)| at <= last) {
            return;
        }
        // One that is too long to be looked at could hide a circle.
        let Some(way) = announce.path.get(..announce.path_length) else {
            return;
        };
        if announce.grandmaster == self.own.clock || way.contains(&self.own.clock) {
            // It comes back to us in a circle.
            return;
        }
        if self.followed != Some(announce.grandmaster) {
            self.begin_anew();
            self.followed = Some(announce.grandmaster);
            self.jumps = None;
        }
        self.was_found = true;
        self.announce = Some((announce, at, every));
    }

    /// What was known about the time is worth nothing any more.
    fn begin_anew(&mut self) {
        self.line = Line::default();
        self.heard = None;
        self.sync = None;
        self.next_generation();
    }

    fn next_generation(&mut self) {
        self.generation += 1;
        self.locked = None;
    }

    fn source(&self) -> Option<Source> {
        let (announce, ..) = self.announce?;
        Some(Source {
            domain: Domain {
                profile: Profile::Gptp8021As,
                number: 0,
                grandmaster: announce.grandmaster,
                time_base: self.generation,
            },
            utc_offset: announce.utc_offset,
            is_tai: announce.is_tai,
            time_traceable: announce.time_traceable,
            frequency_traceable: announce.frequency_traceable,
            accuracy: announce.accuracy,
        })
    }

    pub(super) fn status(&self) -> Status {
        Status {
            link: self.peer.link(),
            neighbour: self.peer.neighbour(),
            announce: self.announce.map(|(announce, ..)| announce),
            locks: self.locks,
            unlocks: self.unlocks,
        }
    }

    pub(super) fn state(&mut self, now: u64) -> (State, Option<Mapping>) {
        let (state, mapping) = self.judge(now);
        let is_locked = matches!(state, State::Locked(_));
        self.locks += u64::from(is_locked && !self.is_locked);
        self.unlocks += u64::from(!is_locked && self.is_locked);
        self.is_locked = is_locked;
        (state, mapping)
    }

    fn judge(&mut self, now: u64) -> (State, Option<Mapping>) {
        let is_live = |&(at, every): &(u64, u64)| now < expires(at, every);
        let has_neighbour = self.peer.neighbour().is_some_and(|of| of.is_capable);
        if !has_neighbour
            || !self
                .announce
                .is_some_and(|(_, at, every)| is_live(&(at, every)))
        {
            self.announce = None;
            if !has_neighbour {
                self.heard = None;
                self.sync = None;
            }
        }
        let is_fresh = self.heard.as_ref().is_some_and(is_live);
        let allowed = self.settings.max_error_ns;
        let allowed = allowed.saturating_mul(1 + u64::from(self.locked.is_some()));
        let unsure = self.way + self.settings.stamp_error_ns;
        let mapping = self.line.mapping(now, unsure);
        let source = self.source();
        if let Some(source) = source {
            let is_certain = is_fresh && self.line.is_certain();
            if let Some(mapping) = mapping.filter(|of| is_certain && of.error <= allowed) {
                self.locked = Some((source, now));
                return (State::Locked(source), Some(mapping));
            }
        }
        if let Some((source, at)) = self.locked {
            let useful = self.settings.max_error_ns.saturating_mul(HOLD_ERRORS);
            let is_recent = now.saturating_sub(at) < HOLD_MOST;
            if let Some(mapping) = mapping.filter(|of| is_recent && of.error <= useful) {
                return (State::Holding(source), Some(mapping));
            }
            // From here on, a jump could not be told from drift.
            self.begin_anew();
            self.jumps = None;
        }
        let state = match self.source() {
            Some(source) => State::Settling(source),
            None if self.was_found => State::Lost,
            None => State::Searching,
        };
        (state, None)
    }
}

#[cfg(test)]
mod tests;
