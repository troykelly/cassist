// SPDX-License-Identifier: Apache-2.0
//! A PTP clock that only follows (IEEE 1588-2008, delay request and response). It has no
//! sockets and reads no clock: it gets each message with the time at which it was read.

use super::{
    estimate::{Change, Estimator, Mapping, Side},
    message::{delay_request, Announce, Body, Message, Port, REQUEST_BYTES},
    Settings, Source, State,
};
use crate::broadcast_clock::Domain;
use std::cmp::Ordering;

const SECOND: u64 = 1_000_000_000;
/// Masters that are remembered.
const MASTERS: usize = 8;
/// So many announcements in four intervals make a master, and so many missing end it.
const QUALIFIED: u8 = 2;
const MISSED: u64 = 3;
/// Without a measurement for so long, the clock is lost.
const NO_SYNC: u64 = 5 * SECOND;
const NO_ANSWER: u64 = 30 * SECOND;
/// After so long, a small jump could not be told from drift.
const FORGET: u64 = 60 * SECOND;

/// From the exponent in a message, kept between 1/128 and 16 seconds.
fn interval(exponent: i8) -> u64 {
    match exponent.clamp(-7, 4) {
        exponent @ 0.. => SECOND << exponent,
        exponent => SECOND >> -exponent,
    }
}

struct Master {
    port: Port,
    announce: Announce,
    heard: u64,
    interval: u64,
    count: u8,
}

impl Master {
    fn is_live(&self, now: u64) -> bool {
        now.saturating_sub(self.heard) <= self.interval * MISSED
    }

    /// The better one is less (figures 27 and 28 of the standard, for one port).
    fn compare(&self, other: &Self) -> Ordering {
        let (a, b) = (&self.announce, &other.announce);
        if a.grandmaster == b.grandmaster {
            return (a.steps, self.port).cmp(&(b.steps, other.port));
        }
        let key = |of: &Announce| (of.priority1, of.quality, of.priority2, of.grandmaster);
        key(a).cmp(&key(b))
    }
}

pub(super) struct Follower {
    settings: Settings,
    port: Port,
    masters: Vec<Master>,
    /// The chosen master and its grandmaster.
    parent: Option<(Port, Source)>,
    /// The grandmaster that the measurements belong to.
    source_before: Option<[u8; 8]>,
    /// Sequence, time of arrival and correction of a message whose time comes later.
    sync: Option<(u16, u64, i64)>,
    /// Sequence and time from a follow-up that came first.
    follow_up: Option<(u16, i128)>,
    sequence: u16,
    /// When the open question was sent.
    asked: Option<u64>,
    ask_at: u64,
    ask_every: u64,
    random: u64,
    estimator: Estimator,
    /// Of each side, the local time of the last measurement.
    measured: Option<[u64; 2]>,
    generation: u64,
    locked: bool,
    was_locked: bool,
}

impl Follower {
    /// `clock` is random and names this follower.
    pub(super) fn new(settings: Settings, clock: [u8; 8]) -> Self {
        Self {
            settings,
            port: Port { clock, number: 1 },
            masters: Vec::new(),
            parent: None,
            source_before: None,
            sync: None,
            follow_up: None,
            sequence: 0,
            asked: None,
            ask_at: 0,
            ask_every: SECOND,
            random: u64::from_ne_bytes(clock) | 1,
            estimator: Estimator::default(),
            measured: None,
            generation: 0,
            locked: false,
            was_locked: false,
        }
    }

    /// `now` is read after the message was received.
    pub(super) fn receive(&mut self, bytes: &[u8], now: u64) {
        let Some(message) = Message::read(bytes) else {
            return;
        };
        if message.domain != self.settings.domain || message.from.clock == self.port.clock {
            return;
        }
        if let Body::Announce(announce) = message.body {
            self.announced(&message, announce, now);
            return;
        }
        if self.parent.map(|(port, _)| port) != Some(message.from) {
            return;
        }
        match message.body {
            Body::Sync { time, two_steps } => {
                if !two_steps {
                    self.synced(now, time + i128::from(message.correction), now);
                } else if let Some((_, time)) = self
                    .follow_up
                    .take_if(|(sequence, _)| *sequence == message.sequence)
                {
                    self.synced(now, time + i128::from(message.correction), now);
                } else {
                    self.sync = Some((message.sequence, now, message.correction));
                }
            }
            Body::FollowUp { time } => {
                let time = time + i128::from(message.correction);
                match self
                    .sync
                    .take_if(|(sequence, ..)| *sequence == message.sequence)
                {
                    Some((_, heard, correction)) => {
                        self.synced(heard, time + i128::from(correction), now);
                    }
                    None => self.follow_up = Some((message.sequence, time)),
                }
            }
            Body::DelayResponse { time, to } => {
                if to != self.port || message.sequence != self.sequence {
                    return;
                }
                let Some(asked) = self.asked.take() else {
                    return;
                };
                self.ask_every = interval(message.interval.max(-3));
                // Our question arrived there after it was sent.
                let limit = time - i128::from(message.correction) - i128::from(asked);
                self.measured(Side::Upper, asked, limit, now);
            }
            Body::DelayRequest | Body::Announce(_) => {}
        }
    }

    /// This message was sent at network time `time`, so it is at least that late now.
    fn synced(&mut self, heard: u64, time: i128, now: u64) {
        self.measured(Side::Lower, heard, time - i128::from(heard), now);
    }

    fn measured(&mut self, side: Side, at: u64, limit: i128, now: u64) {
        // Far less than an `i64` can hold, so that sums fit. This is the year 2115.
        let Some(limit) = i64::try_from(limit)
            .ok()
            .filter(|limit| limit.unsigned_abs() < 1 << 62)
        else {
            return;
        };
        match self.estimator.submit(side, at, limit, now) {
            Change::None => {}
            // Only a question can show that the time went back. So do not wait for it.
            Change::Doubt => self.ask_at = now,
            Change::Jump => self.next_generation(),
        }
        self.measured.get_or_insert([now; 2])[side as usize] = now;
    }

    fn next_generation(&mut self) {
        self.generation += 1;
        self.locked = false;
        if let Some((_, source)) = &mut self.parent {
            source.domain.time_base = self.generation;
        }
    }

    fn announced(&mut self, message: &Message, announce: Announce, now: u64) {
        if announce.steps >= 255 || announce.grandmaster == self.port.clock {
            return;
        }
        let interval = interval(message.interval);
        self.masters.retain(|master| master.is_live(now));
        let known = self
            .masters
            .iter_mut()
            .find(|master| master.port == message.from);
        if let Some(master) = known {
            master.announce = announce;
            master.heard = now;
            master.interval = interval;
            master.count = master.count.saturating_add(1);
        } else if self.masters.len() < MASTERS {
            self.masters.push(Master {
                port: message.from,
                announce,
                heard: now,
                interval,
                count: 1,
            });
        }
        self.choose(now);
    }

    fn choose(&mut self, now: u64) {
        let best = self
            .masters
            .iter()
            .filter(|master| master.count >= QUALIFIED && master.is_live(now))
            .min_by(|a, b| a.compare(b));
        let Some(best) = best else {
            self.parent = None;
            self.locked = false;
            return;
        };
        let (port, announce) = (best.port, best.announce);
        let other_port = self.parent.map(|(port, _)| port) != Some(port);
        let old = self.measured.map(|measured| measured[0].max(measured[1]));
        let old = old.is_some_and(|last| now.saturating_sub(last) > FORGET);
        if self.source_before != Some(announce.grandmaster) || (other_port && old) {
            self.estimator = Estimator::default();
            self.measured = None;
            self.source_before = Some(announce.grandmaster);
            self.next_generation();
        }
        if other_port {
            self.sync = None;
            self.follow_up = None;
            self.asked = None;
            self.ask_at = now;
        }
        self.parent = Some((
            port,
            Source {
                domain: Domain {
                    profile: self.settings.profile,
                    number: self.settings.domain,
                    grandmaster: announce.grandmaster,
                    time_base: self.generation,
                },
                utc_offset: announce.utc_offset,
                is_tai: announce.is_tai,
                traceable: announce.traceable,
            },
        ));
    }

    /// A question to send at once, if one is due. `now` is read just before.
    pub(super) fn question(&mut self, now: u64) -> Option<[u8; REQUEST_BYTES]> {
        self.parent?;
        if now < self.ask_at {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.asked = Some(now);
        // At random times, so that many followers do not ask all at once.
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.ask_at = now + self.ask_every / 2 + self.random % self.ask_every;
        Some(delay_request(
            self.settings.domain,
            self.port,
            self.sequence,
        ))
    }

    /// When something is to be done, even if no message comes.
    pub(super) fn wake_at(&self) -> Option<u64> {
        self.parent.map(|_| self.ask_at)
    }

    pub(super) fn state(&mut self, now: u64) -> (State, Option<Mapping>) {
        if self.masters.iter().any(|master| {
            Some(master.port) == self.parent.map(|(port, _)| port) && !master.is_live(now)
        }) {
            self.masters.retain(|master| master.is_live(now));
            self.choose(now);
        }
        let Some((_, source)) = self.parent else {
            let state = match self.was_locked {
                true => State::Lost,
                false => State::Searching,
            };
            return (state, None);
        };
        let fresh = self.measured.is_some_and(|[lower, upper]| {
            now.saturating_sub(lower) <= NO_SYNC && now.saturating_sub(upper) <= NO_ANSWER
        });
        let mapping = self.estimator.mapping(now).filter(|mapping| {
            // Once locked, it may be a little worse. That avoids changing back and forth.
            fresh && mapping.error <= self.settings.max_error_ns << u8::from(self.locked)
        });
        self.locked = mapping.is_some();
        self.was_locked |= self.locked;
        let state = match self.locked {
            true => State::Locked(source),
            false => State::Settling(source),
        };
        (state, mapping)
    }
}

#[cfg(test)]
mod tests {
    use super::{super::message::made_up, *};
    use crate::broadcast_clock::Profile;

    const MS: u64 = 1_000_000;
    const AHEAD: u64 = 1_800_000_000 * SECOND;

    fn port(clock: u8) -> Port {
        Port {
            clock: [clock; 8],
            number: 1,
        }
    }

    fn follower() -> Follower {
        let settings = Settings {
            profile: Profile::SmpteSt2059,
            domain: 0,
            interface: std::net::Ipv4Addr::LOCALHOST,
            max_error_ns: MS,
        };
        Follower::new(settings, [7; 8])
    }

    /// One master for some seconds: a message each 125 ms, with 100 us each way. Returns
    /// the last state. Another master, or a jump, may take two seconds to be noticed.
    fn play(
        follower: &mut Follower,
        master: (Port, u8),
        from: u64,
        seconds: u64,
        ahead: u64,
        two_steps: bool,
    ) -> State {
        let (master, priority) = master;
        let mut last = State::Searching;
        for turn in 0..seconds * 8 {
            let sent = from * SECOND + turn * 125 * MS;
            let heard = sent + MS / 10;
            let sequence = (from * 8 + turn) as u16;
            if turn % 8 == 0 {
                follower.receive(&made_up::announce(master, sequence, priority), heard);
            }
            let time = made_up::time(sent + ahead);
            if two_steps {
                let nothing = made_up::time(0);
                let sync = made_up::message(0, [2, 0], master, sequence, -3, &nothing);
                let after = made_up::message(8, [0, 0], master, sequence, -3, &time);
                // Now and then the second message overtakes the first.
                let late = heard + MS;
                match turn % 5 {
                    0 => {
                        follower.receive(&after, heard);
                        follower.receive(&sync, heard);
                    }
                    _ => {
                        follower.receive(&sync, heard);
                        follower.receive(&after, late);
                    }
                }
            } else {
                let sync = made_up::message(0, [0, 0], master, sequence, -3, &time);
                follower.receive(&sync, heard);
            }
            let asked = heard + 2 * MS;
            if let Some(question) = follower.question(asked) {
                let arrived = asked + MS / 10 + ahead;
                let answer = made_up::response(master, &question, arrived);
                follower.receive(&answer, asked + MS / 5);
            }
            let (state, mapping) = follower.state(sent + 100 * MS);
            last = state;
            if let Some(mapping) = mapping.filter(|_| turn >= 16) {
                assert!(matches!(state, State::Locked(_)));
                let wrong = mapping.offset.abs_diff(ahead as i64);
                assert!(wrong <= mapping.error, "{turn}: {wrong} {}", mapping.error);
            }
        }
        last
    }

    fn time_base(state: State) -> u64 {
        match state {
            State::Locked(source) => source.domain.time_base,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn follows_a_master_with_one_or_two_steps_and_says_when_it_is_gone() {
        for two_steps in [false, true] {
            let mut follower = follower();
            assert_eq!(follower.state(1).0, State::Searching);
            let state = play(&mut follower, (port(1), 9), 1, 10, AHEAD, two_steps);
            assert_eq!(time_base(state), 1);
            // Three announcements are missing.
            assert!(matches!(follower.state(12 * SECOND).0, State::Locked(_)));
            assert_eq!(follower.state(15 * SECOND), (State::Lost, None));
            assert_eq!(follower.question(15 * SECOND), None);
            // The same clock comes back, and nothing has to be worked out again.
            let state = play(&mut follower, (port(1), 9), 20, 5, AHEAD, two_steps);
            assert_eq!(time_base(state), 1);
        }
    }

    #[test]
    fn a_better_grandmaster_or_a_jump_starts_a_new_time_base() {
        let mut follower = follower();
        play(&mut follower, (port(2), 9), 1, 10, AHEAD, false);
        let state = play(&mut follower, (port(3), 8), 11, 10, AHEAD + SECOND, false);
        assert_eq!(time_base(state), 2);
        let state = play(&mut follower, (port(3), 8), 21, 10, AHEAD - SECOND, false);
        assert_eq!(time_base(state), 3);
        // A worse one is not followed.
        for turn in 0..3 {
            let at = 31 * SECOND + turn * MS;
            follower.receive(&made_up::announce(port(1), turn as u16, 100), at);
        }
        assert_eq!(time_base(follower.state(31 * SECOND + 3 * MS).0), 3);
    }

    #[test]
    fn another_domain_a_stranger_and_an_old_answer_change_nothing() {
        let mut follower = follower();
        let mut other = made_up::announce(port(1), 1, 1);
        other[4] = 5;
        for _ in 0..3 {
            follower.receive(&other, SECOND);
            follower.receive(&made_up::announce(port(7), 1, 1), SECOND);
        }
        assert_eq!(follower.state(SECOND).0, State::Searching);
        play(&mut follower, (port(1), 9), 1, 10, AHEAD, false);
        let before = follower.estimator.mapping(11 * SECOND);
        let wrong = made_up::time(5);
        let sync = made_up::message(0, [0, 0], port(4), 1, -3, &wrong);
        let question = follower.question(20 * SECOND).unwrap();
        let mut old = question;
        old[31] ^= 1;
        for _ in 0..3 {
            follower.receive(&sync, 11 * SECOND);
            follower.receive(&made_up::response(port(1), &old, 5), 11 * SECOND);
            follower.receive(&made_up::response(port(4), &question, 5), 11 * SECOND);
        }
        assert_eq!(follower.estimator.mapping(11 * SECOND), before);
    }
}
