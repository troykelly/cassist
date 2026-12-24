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
/// Without a measurement for so long, the clock is not locked.
const NO_SYNC: u64 = 5 * SECOND;
const NO_ANSWER: u64 = 30 * SECOND;
/// A clock that is gone is of use until its error is so many times the largest one allowed.
const HOLD_ERRORS: u64 = 5;
/// Never asks more often than this.
const ASK_LEAST: u64 = SECOND / 8;
/// An open question is given up after this. Before, no other one is asked: else an answer
/// that takes longer than the time between two questions would never count.
const WAIT: u64 = SECOND;
const LATE_EVERY: u64 = SECOND;
/// A clock that is gone is held no longer than this.
const HOLD_MOST: u64 = 30 * SECOND;

/// From the exponent in a message, kept between 1/128 and 64 seconds.
fn interval(exponent: i8) -> u64 {
    match exponent.clamp(-7, 6) {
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
    /// When the last one was sent.
    asked_last: u64,
    ask_at: u64,
    /// Since when an answer is wanted sooner. Only one to a later question counts for it.
    wanted: Option<u64>,
    /// When that was wanted last because messages came late.
    late_at: u64,
    ask_every: u64,
    random: u64,
    estimator: Estimator,
    /// Of each side, the local time of the last measurement.
    measured: Option<[u64; 2]>,
    generation: u64,
    #[cfg(test)]
    jumps: u32,
    /// The clock that was locked last, while its time is of use.
    locked: Option<Source>,
    locked_at: u64,
    /// A clock was found at some time.
    was_found: bool,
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
            asked_last: 0,
            ask_at: 0,
            wanted: None,
            late_at: 0,
            ask_every: SECOND,
            random: u64::from_ne_bytes(clock) | 1,
            estimator: Estimator::default(),
            measured: None,
            generation: 0,
            #[cfg(test)]
            jumps: 0,
            locked: None,
            locked_at: 0,
            was_found: false,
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
                self.wanted = self.wanted.filter(|wanted| asked < *wanted);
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
            Change::Doubt => self.ask_now(now),
            Change::Ask if self.estimator.is_contradicted() => {
                self.wanted.get_or_insert(now);
            }
            // Not too often.
            Change::Ask if now >= self.late_at + LATE_EVERY || self.late_at == 0 => {
                self.late_at = now;
                self.wanted.get_or_insert(now);
            }
            Change::Ask => {}
            Change::Jump => {
                #[cfg(test)]
                {
                    self.jumps += 1;
                }
                self.next_generation();
            }
        }
        self.measured.get_or_insert([now; 2])[side as usize] = now;
    }

    /// Forgets an open question: its answer can come from before a change.
    fn ask_now(&mut self, now: u64) {
        self.asked = None;
        self.wanted = Some(now);
    }

    /// This program stood still for `gap`.
    pub(super) fn stalled(&mut self, gap: u64, now: u64) {
        self.estimator.stalled(gap, now);
        if self.parent.is_some() {
            self.wanted.get_or_insert(now);
        }
    }

    /// The local time of the last measurement of each side.
    pub(super) fn last_measured(&self) -> Option<[u64; 2]> {
        self.measured
    }

    /// Its own identity and domain, for a filter of messages.
    pub(super) fn identity(&self) -> (Port, u8) {
        (self.port, self.settings.domain)
    }

    fn next_generation(&mut self) {
        self.generation += 1;
        self.locked = None;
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
        } else {
            self.remember(Master {
                port: message.from,
                announce,
                heard: now,
                interval,
                count: 1,
            });
        }
        self.choose(now);
    }

    /// If there is no room, only instead of a worse one that is not followed.
    fn remember(&mut self, new: Master) {
        if self.masters.len() < MASTERS {
            self.masters.push(new);
            return;
        }
        let followed = self.parent.map(|(port, _)| port);
        let others = self.masters.iter_mut();
        let worst = others
            .filter(|master| Some(master.port) != followed)
            .max_by(|a, b| a.compare(b));
        if let Some(worst) = worst.filter(|worst| new.compare(worst).is_lt()) {
            *worst = new;
        }
    }

    fn choose(&mut self, now: u64) {
        let best = self
            .masters
            .iter()
            .filter(|master| master.count >= QUALIFIED && master.is_live(now))
            .min_by(|a, b| a.compare(b));
        let Some(best) = best else {
            self.parent = None;
            return;
        };
        let (port, announce) = (best.port, best.announce);
        let other_port = self.parent.map(|(port, _)| port) != Some(port);
        // Once the old time is of no more use, the way to this master starts again too.
        let is_new = self.source_before != Some(announce.grandmaster)
            || (other_port && self.locked.is_none());
        if is_new {
            self.estimator = Estimator::default();
            self.measured = None;
            self.source_before = Some(announce.grandmaster);
            self.next_generation();
        }
        if other_port || is_new {
            self.sync = None;
            self.follow_up = None;
            self.ask_now(now);
        }
        self.was_found = true;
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
                time_traceable: announce.time_traceable,
                frequency_traceable: announce.frequency_traceable,
                accuracy: announce.quality.1,
            },
        ));
    }

    /// A question to send at once, if one is due. `now` is read just before.
    pub(super) fn question(&mut self, now: u64) -> Option<[u8; REQUEST_BYTES]> {
        if now < self.wake_at()? {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.asked = Some(now);
        self.asked_last = now;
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
        self.parent?;
        let next = match self.wanted {
            Some(_) => self.asked_last + ASK_LEAST,
            None => self.ask_at,
        };
        let answered = self.asked.map_or(0, |asked| asked + WAIT);
        Some(next.max(answered))
    }

    /// Nothing changes until a message comes.
    pub(super) fn is_idle(&self) -> bool {
        self.parent.is_none() && self.locked.is_none()
    }

    /// Whether the time from a master arrives.
    pub(super) fn is_hearing(&self, now: u64) -> bool {
        self.parent.is_some()
            && self
                .measured
                .is_some_and(|[lower, _]| now.saturating_sub(lower) <= NO_SYNC)
    }

    pub(super) fn state(&mut self, now: u64) -> (State, Option<Mapping>) {
        let parent = self.parent.map(|(port, _)| port);
        let is_gone = |master: &Master| Some(master.port) == parent && !master.is_live(now);
        if self.masters.iter().any(is_gone) {
            self.masters.retain(|master| master.is_live(now));
            self.choose(now);
        }
        let fresh = self.parent.is_some()
            && self.measured.is_some_and(|[lower, upper]| {
                now.saturating_sub(lower) <= NO_SYNC
                    && now.saturating_sub(upper) <= NO_ANSWER.max(4 * self.ask_every)
            });
        // Once locked, it may be a little worse. That avoids changing back and forth.
        let allowed = self.settings.max_error_ns;
        let allowed = allowed.saturating_mul(1 + u64::from(self.locked.is_some()));
        let mapping = self.estimator.steady(now);
        if let Some((_, source)) = self.parent {
            // If something does not fit, the time goes on, but it is no lock.
            let is_certain = fresh && self.estimator.is_certain();
            if let Some(mapping) = mapping.filter(|mapping| is_certain && mapping.error <= allowed)
            {
                self.locked = Some(source);
                self.locked_at = now;
                return (State::Locked(source), Some(mapping));
            }
        }
        if let Some(source) = self.locked {
            // The limits go on loosening by what is known about the speed.
            let useful = self.settings.max_error_ns.saturating_mul(HOLD_ERRORS);
            let is_recent = now.saturating_sub(self.locked_at) <= HOLD_MOST;
            let mapping = mapping.filter(|mapping| is_recent && mapping.error <= useful);
            if let Some(mapping) = mapping {
                return (State::Holding(source), Some(mapping));
            }
            // From here on, a jump could not be told from drift. So whatever comes next is new.
            self.next_generation();
        }
        let state = match self.parent {
            Some((_, source)) => State::Settling(source),
            None if self.was_found => State::Lost,
            None => State::Searching,
        };
        (state, None)
    }
}

#[cfg(test)]
mod tests {
    use super::{super::message::made_up, *};
    use crate::{broadcast_clock::Profile, io::RawTime};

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
            max_error_ns: 2 * MS,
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
            // Three announcements are missing. The time goes on, less and less exactly.
            assert!(matches!(follower.state(12 * SECOND).0, State::Locked(_)));
            let mut last = 0;
            for second in 15..38 {
                let (state, mapping) = follower.state(second * SECOND);
                let State::Holding(source) = state else {
                    panic!("{second}: {state:?}");
                };
                assert_eq!(source.domain.time_base, 1);
                let mapping = mapping.unwrap();
                assert!(mapping.offset.abs_diff(AHEAD as i64) <= mapping.error);
                assert!(mapping.error > last);
                last = mapping.error;
            }
            // It comes back in time, and nothing has to be worked out again.
            let state = play(&mut follower, (port(1), 9), 38, 10, AHEAD, two_steps);
            assert_eq!(time_base(state), 1);
            // Until it is of no more use.
            assert_eq!(follower.state(1_000 * SECOND), (State::Lost, None));
            assert_eq!(follower.question(1_000 * SECOND), None);
            let state = play(&mut follower, (port(1), 9), 1_001, 5, AHEAD, two_steps);
            assert!(time_base(state) > 1);
        }
    }

    #[test]
    fn a_clock_that_was_known_only_briefly_is_held_for_a_shorter_time() {
        let held = |seconds: u64| {
            let mut follower = follower();
            let state = play(&mut follower, (port(1), 9), 1, seconds, AHEAD, false);
            assert!(matches!(state, State::Locked(_)));
            (0..1_000)
                .take_while(|second| follower.state((1 + seconds + second) * SECOND).1.is_some())
                .count()
        };
        let (briefly, long) = (held(3), held(40));
        println!("held for {briefly} s after 3 s, and for {long} s after 40 s");
        // 30 s after the lock, which itself ends some seconds after the last message.
        assert!(briefly >= 3 && (30..36).contains(&long) && long > 2 * briefly);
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
        let before = follower.estimator.steady(11 * SECOND);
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
        assert_eq!(follower.estimator.steady(11 * SECOND), before);
    }

    #[test]
    fn corrections_from_the_network_count_in_each_message() {
        // Each way takes 5 ms, of which the network says that it was 4.9 ms.
        const WAY: u64 = 5 * MS;
        let mut known = [0; 8];
        known.copy_from_slice(&((4_900_000_i64) << 16).to_be_bytes());
        for two_steps in [false, true] {
            let mut follower = follower();
            for turn in 0..80 {
                let sent = SECOND + turn * 125 * MS;
                let sequence = turn as u16;
                if turn % 8 == 0 {
                    follower.receive(&made_up::announce(port(1), sequence, 9), sent);
                }
                let time = made_up::time(sent + AHEAD);
                if two_steps {
                    let nothing = made_up::time(0);
                    let sync = made_up::message(0, [2, 0], port(1), sequence, -3, &nothing);
                    let mut after = made_up::message(8, [0, 0], port(1), sequence, -3, &time);
                    after[8..16].copy_from_slice(&known);
                    follower.receive(&sync, sent + WAY);
                    follower.receive(&after, sent + WAY);
                } else {
                    let mut sync = made_up::message(0, [0, 0], port(1), sequence, -3, &time);
                    sync[8..16].copy_from_slice(&known);
                    follower.receive(&sync, sent + WAY);
                }
                let asked = sent + 6 * MS;
                if let Some(question) = follower.question(asked) {
                    let mut answer = made_up::response(port(1), &question, asked + WAY + AHEAD);
                    answer[8..16].copy_from_slice(&known);
                    follower.receive(&answer, asked + 2 * WAY);
                }
            }
            let (state, mapping) = follower.state(11 * SECOND);
            let mapping = mapping.unwrap();
            assert!(matches!(state, State::Locked(_)));
            assert!(mapping.offset.abs_diff(AHEAD as i64) <= mapping.error);
            // Without the corrections it would be 5 ms.
            assert!(mapping.error < 300_000, "{}", mapping.error);
        }
    }

    /// Announces each for some seconds, in turn, and says which one is followed.
    fn followed(masters: &[Vec<u8>]) -> Option<Port> {
        let mut follower = follower();
        for second in 1..6 {
            for announcement in masters {
                follower.receive(announcement, second * SECOND);
            }
        }
        follower.parent.map(|(port, _)| port)
    }

    #[test]
    fn the_best_master_wins_in_the_order_of_the_standard() {
        // Priority 1, class, accuracy, variance, priority 2, identity.
        let master = |clock: u8, fields: [u8; 5], grandmaster: u8, steps: u8| {
            let mut bytes = made_up::announce(port(clock), 1, fields[0]);
            bytes[48] = fields[1];
            bytes[49] = fields[2];
            bytes[50] = fields[3];
            bytes[52] = fields[4];
            bytes[53..61].fill(grandmaster);
            bytes[62] = steps;
            bytes
        };
        let middle = [5; 5];
        for place in 0..5 {
            // Better in one field, and worse in all that count less.
            let mut better = [9; 5];
            better[..place].fill(5);
            better[place] = 4;
            let masters = [master(1, middle, 1, 0), master(2, better, 2, 0)];
            assert_eq!(followed(&masters), Some(port(2)), "{place}");
        }
        let masters = [master(2, middle, 2, 0), master(1, middle, 1, 3)];
        assert_eq!(followed(&masters), Some(port(1)));
        // The same grandmaster over two ways: the shorter one.
        let masters = [master(1, middle, 3, 4), master(2, middle, 3, 2)];
        assert_eq!(followed(&masters), Some(port(2)));
        // More bad ones than are remembered.
        let mut masters: Vec<_> = (10..18)
            .map(|clock| master(clock, [200; 5], clock, 0))
            .collect();
        masters.push(master(1, [1; 5], 1, 0));
        assert_eq!(followed(&masters), Some(port(1)));
    }

    #[test]
    fn a_new_grandmaster_behind_the_same_port_gets_no_old_answer() {
        let mut follower = follower();
        play(&mut follower, (port(1), 9), 1, 10, AHEAD, false);
        let now = 11 * SECOND + 500 * MS;
        let question = follower
            .question(now)
            .or_else(|| follower.question(13 * SECOND));
        let question = question.unwrap();
        let mut other = made_up::announce(port(1), 99, 9);
        other[53..61].fill(4);
        follower.receive(&other, 13 * SECOND + 1);
        let old = made_up::response(port(1), &question, 13 * SECOND + AHEAD);
        follower.receive(&old, 13 * SECOND + 2);
        assert_eq!(follower.measured, None);
    }

    #[test]
    fn impossible_messages_do_not_make_it_ask_without_end() {
        let mut follower = follower();
        play(&mut follower, (port(1), 9), 1, 10, AHEAD, false);
        let mut questions = 0;
        for turn in 0..1_000_u64 {
            let now = 11 * SECOND + turn * MS;
            let ahead = AHEAD + (turn % 2) * SECOND;
            let time = made_up::time(now + ahead);
            let sync = made_up::message(0, [0, 0], port(1), turn as u16, -3, &time);
            follower.receive(&sync, now);
            questions += usize::from(follower.question(now).is_some());
        }
        assert!(questions <= 9, "{questions}");
    }

    #[test]
    fn a_slow_answer_counts_however_many_messages_come_before_it() {
        for (syncs, delay) in [(8, 130 * MS), (32, 35 * MS), (128, 10 * MS), (8, 700 * MS)] {
            for jump in [0, SECOND] {
                let mut follower = follower();
                let mut answers: Vec<(u64, Vec<u8>)> = Vec::new();
                let (mut known, mut all) = (0, 0);
                for turn in 0..60 * syncs {
                    let now = SECOND + turn * SECOND / syncs;
                    let ahead = AHEAD + if turn >= 20 * syncs { jump } else { 0 };
                    if turn % syncs == 0 {
                        follower.receive(&made_up::announce(port(1), turn as u16, 9), now);
                    }
                    for (_, answer) in answers.extract_if(.., |(at, _)| *at <= now) {
                        follower.receive(&answer, now);
                    }
                    let sent = now - MS / 10;
                    let time = made_up::time(sent + ahead);
                    let sync = made_up::message(0, [0, 0], port(1), turn as u16, -3, &time);
                    follower.receive(&sync, now);
                    if let Some(question) = follower.question(now) {
                        let arrived = now + MS / 10 + ahead;
                        answers.push((now + delay, made_up::response(port(1), &question, arrived)));
                    }
                    let state = follower.state(now).0;
                    if turn >= 25 * syncs {
                        all += 1;
                        known += u64::from(matches!(state, State::Locked(_)));
                    }
                }
                assert_eq!(known, all, "{syncs} a second, answer after {delay}, {jump}");
            }
        }
    }

    /// Everything in this program and in the master stands still at any place, for up to 300 ms.
    /// Messages wait, answers come late, and what was read waits before it is used.
    struct Stalls(u64);

    impl Stalls {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            match self.0 % 8 {
                0 => (self.0 >> 8) % (300 * MS),
                1 | 2 => (self.0 >> 8) % (5 * MS),
                _ => (self.0 >> 8) % (MS / 20),
            }
        }
    }

    #[derive(Debug, Default)]
    struct Seen {
        /// Looks that were locked.
        locked: u32,
        /// How often a lock claimed too much before a message showed the jump, and after that.
        before: u32,
        after: u32,
        /// Jumps that the follower found.
        jumps: u32,
        /// New time bases without a jump, after there was no time for a while and without that.
        after_a_gap: u32,
        from_nothing: u32,
        /// Whether whoever kept something from before the jump was told, by a new time base.
        is_told: bool,
    }

    fn with_stalls(seed: u64, jump: i64) -> Seen {
        const HALF: u64 = 40 * SECOND;
        let mut follower = follower();
        let mut stalls = Stalls(seed * 7_919);
        let truth = |now: u64| match now < HALF {
            true => now + AHEAD,
            false => (now + AHEAD).saturating_add_signed(jump),
        };
        // Arrival, when the question was sent, the time in it, and the message.
        let mut queue: Vec<(u64, Option<u64>, u64, Vec<u8>)> = Vec::new();
        for turn in 0..80 * 8_u64 {
            let sent = SECOND + turn * SECOND / 8;
            let sequence = turn as u16;
            if turn % 8 == 0 {
                queue.push((sent, None, 0, made_up::announce(port(1), sequence, 9)));
            }
            // The master stands still after it looked at its clock.
            let time = made_up::time(truth(sent));
            let sync = made_up::message(0, [0, 0], port(1), sequence, -3, &time);
            queue.push((sent + 50_000 + stalls.next(), None, truth(sent), sync));
        }
        let mut seen = Seen::default();
        let (mut last, mut base_before, mut had_gap, mut jumps) = (None, None, false, 0);
        let (mut now, mut shown, mut claim) = (SECOND, false, None);
        while now < 80 * SECOND {
            queue.sort_by_key(|(arrives, ..)| *arrives);
            let next = queue.first().map_or(u64::MAX, |(arrives, ..)| *arrives);
            let wake = follower.wake_at().unwrap_or(u64::MAX);
            let planned = now.max(next.min(wake).min(now + SECOND / 4));
            let woken = planned + stalls.next();
            if woken - planned > super::super::run::STALL_NS {
                follower.stalled(woken - planned, woken);
            }
            now = woken;
            if next <= now {
                let (_, asked, time, bytes) = queue.remove(0);
                now += stalls.next();
                // Whether it contradicts what was claimed last. This judge knows only the
                // claims, the messages and the truth, and no rule of the follower.
                let claimed = |local| {
                    let claim = claim.as_ref()?;
                    super::super::network_time(claim, 10 * SECOND, RawTime::from_ns(local))
                };
                shown |= now > HALF
                    && match asked {
                        None if bytes[0] == 0 => {
                            claimed(now).is_some_and(|claim| time > claim.ns + claim.error_ns)
                        }
                        Some(asked) => {
                            claimed(asked).is_some_and(|claim| time < claim.ns - claim.error_ns)
                        }
                        None => false,
                    };
                follower.receive(&bytes, now);
            }
            if let Some(question) = follower.question(now) {
                let arrives = now + stalls.next() + 50_000 + stalls.next();
                let answer = made_up::response(port(1), &question, truth(arrives));
                let back = arrives + stalls.next() + 50_000;
                queue.push((back, Some(now), truth(arrives), answer));
            }
            let (state, mapping) = follower.state(now);
            claim = mapping.filter(|_| matches!(state, State::Locked(_)));
            had_gap |= mapping.is_none();
            // Somebody reads it later.
            let read = now + stalls.next();
            if let (State::Locked(source), Some(mapping)) = (state, mapping) {
                seen.locked += 1;
                let base = source.domain.time_base;
                if last.is_some_and(|last| last != base) && follower.jumps == jumps {
                    match had_gap {
                        true => seen.after_a_gap += 1,
                        false => seen.from_nothing += 1,
                    }
                }
                last = Some(base);
                jumps = follower.jumps;
                had_gap = false;
                if now < HALF {
                    base_before = Some(base);
                }
                seen.is_told = base_before != Some(base);
                let time =
                    super::super::network_time(&mapping, 10 * SECOND, RawTime::from_ns(read))
                        .unwrap();
                if time.ns.abs_diff(truth(read)) > time.error_ns {
                    match shown {
                        true => seen.after += 1,
                        false => seen.before += 1,
                    }
                }
            }
        }
        seen.jumps = follower.jumps;
        seen
    }

    #[test]
    fn stalls_of_300_ms_never_make_a_false_claim_or_a_jump() {
        let (mut least, mut gaps) = (u32::MAX, 0);
        for seed in 1..=400 {
            let seen = with_stalls(seed, 0);
            let wrong = [seen.before, seen.after, seen.jumps, seen.from_nothing];
            assert_eq!(wrong, [0; 4], "{seed}: {seen:?}");
            least = least.min(seen.locked);
            gaps += seen.after_a_gap;
        }
        println!("locked at {least} looks at least, {gaps} new bases after no time");
        assert!(least > 200, "{least}");
    }

    #[test]
    fn after_a_jump_nothing_false_is_claimed_once_a_message_shows_it() {
        let mut all_wrong = 0;
        let sizes = [
            500,
            700,
            1_000,
            1_500,
            3_000,
            5_000,
            20_000,
            50_000,
            1_000_000_i64,
        ];
        for us in sizes.into_iter().flat_map(|us| [us, -us]) {
            let (mut unnoticed, mut worst, mut wrong) = (0, 0, Vec::new());
            for seed in 1..=600 {
                let seen = with_stalls(seed, us * 1_000);
                if seen.after + seen.from_nothing > 0 || seen.jumps > 1 {
                    wrong.push((seed, seen.after, seen.from_nothing, seen.jumps));
                }
                unnoticed += u32::from(!seen.is_told);
                worst = worst.max(seen.before);
            }
            println!("{us} us: no new time base in {unnoticed} of 600, false looks {worst}");
            println!("   wrong: {wrong:?}");
            all_wrong += wrong.len();
            // Smaller ones can look like messages that were long on their way.
            all_wrong += usize::from(us.abs() >= 20_000 && unnoticed > 0);
        }
        assert_eq!(all_wrong, 0);
    }

    #[test]
    fn a_lost_answer_after_a_jump_is_asked_for_again_soon() {
        for jump in [SECOND as i64, -(SECOND as i64)] {
            let mut follower = follower();
            play(&mut follower, (port(1), 9), 1, 10, AHEAD, false);
            follower.ask_every = 64 * SECOND;
            let ahead = AHEAD.saturating_add_signed(jump);
            let mut questions = Vec::new();
            for turn in 0..64_u64 {
                let now = 11 * SECOND + turn * SECOND / 8;
                if turn % 8 == 0 {
                    follower.receive(&made_up::announce(port(1), turn as u16, 9), now);
                }
                let time = made_up::time(now - MS / 10 + ahead);
                let sync = made_up::message(0, [0, 0], port(1), turn as u16, -3, &time);
                follower.receive(&sync, now);
                if follower.question(now).is_some() {
                    questions.push(turn);
                }
            }
            // One a second, and never one while another is open.
            assert!((6..=9).contains(&questions.len()), "{jump}: {questions:?}");
        }
    }

    /// Plays 200 s with so many messages a second and random delays. The master allows one
    /// question in `every` seconds. The time jumps after 100 s. Returns the part of the looks
    /// that were locked, how often the lock was lost, the questions, whether the jump was told
    /// by a new time base, and the false claims after 2 s.
    fn long_run(
        (syncs, every): (u64, i8),
        delay: impl Fn(u64) -> u64,
        jump: i64,
        seed: u64,
    ) -> (f64, u32, u32, bool, u32) {
        const HALF: u64 = 100 * SECOND;
        let mut follower = follower();
        let mut random = Stalls(seed * 7_919);
        // Else all of them would ask at the same moments.
        for _ in 0..8 {
            random.next();
        }
        follower.random = random.0 | 1;
        let truth = |now: u64| match now < HALF {
            true => now + AHEAD,
            false => (now + AHEAD).saturating_add_signed(jump),
        };
        let mut answers: Vec<(u64, Vec<u8>)> = Vec::new();
        let (mut looks, mut locked, mut lost, mut questions, mut wrong) = (0, 0, 0, 0, 0);
        let (mut was_locked, mut before, mut last) = (false, None, None);
        for turn in 0..199 * syncs {
            let now = SECOND + turn * SECOND / syncs;
            for (_, answer) in answers.extract_if(.., |(at, _)| *at <= now) {
                follower.receive(&answer, now);
            }
            if turn % syncs == 0 {
                follower.receive(&made_up::announce(port(1), turn as u16, 9), now);
            }
            random.next();
            let time = made_up::time(truth(now - delay(random.0 >> 9)));
            let sync = made_up::message(0, [0, 0], port(1), turn as u16, -3, &time);
            follower.receive(&sync, now);
            if let Some(question) = follower.question(now) {
                questions += 1;
                random.next();
                let there = now + delay(random.0 >> 9);
                let mut answer = made_up::response(port(1), &question, truth(there));
                answer[33] = every as u8;
                answers.push((there + delay(random.0 >> 21), answer));
            }
            let (state, mapping) = follower.state(now);
            let is_locked = matches!(state, State::Locked(_));
            looks += 1;
            lost += u32::from(was_locked && !is_locked);
            was_locked = is_locked;
            if let (State::Locked(source), Some(mapping)) = (state, mapping) {
                locked += 1;
                let base = Some(source.domain.time_base);
                match now < HALF {
                    true => before = base,
                    false => last = base,
                }
                let off = mapping.offset.abs_diff(truth(now) as i64 - now as i64);
                let is_soon = (HALF..HALF + 2 * SECOND).contains(&now);
                wrong += u32::from(off > mapping.error && !is_soon);
            }
        }
        let is_told = last.is_some() && last != before;
        (
            f64::from(locked) / f64::from(looks),
            lost,
            questions,
            is_told,
            wrong,
        )
    }

    #[test]
    fn a_busy_network_costs_no_lock_and_few_questions() {
        let normal = |random: u64| 20_000 + random % (2 * MS);
        // Three of four come 3.4 ms late.
        let jammed = |random: u64| match random % 4 {
            0 => 20_000,
            _ => 3_400_000,
        };
        for syncs in [8, 128] {
            for (name, (part, lost, questions, _, wrong)) in [
                ("normal", long_run((syncs, 0), normal, 0, 5)),
                ("jammed", long_run((syncs, 0), jammed, 0, 5)),
            ] {
                println!("{syncs} {name}: locked {part:.3}, lost {lost}, {questions} questions");
                assert_eq!(wrong, 0);
                assert!(questions <= 450, "{questions}");
                assert!(part > if name == "normal" { 0.97 } else { 0.8 }, "{part}");
            }
        }
    }

    #[test]
    fn a_jump_is_told_also_if_the_master_allows_few_questions() {
        for every in [0, 2, 3, 4, 6] {
            for ms in [5, 20, -5, -20] {
                let runs = (1..=100).map(|seed| {
                    let delay = |random: u64| 20_000 + random % (MS / 5);
                    long_run((8, every), delay, ms * MS as i64, seed)
                });
                let (mut told, mut known) = (0, 0);
                for (_, _, _, is_told, wrong) in runs {
                    told += u32::from(is_told);
                    known += u32::from(wrong > 0);
                }
                println!(
                    "one in {} s, {ms} ms: told in {told} of 100, false after 2 s in {known}",
                    1 << every
                );
                // In 64 s, some runs have too few answers to know the time well.
                assert!(
                    told >= if every == 6 { 95 } else { 100 },
                    "{every} {ms}: {told}"
                );
                // Before that, another test looks at whether a message shows it.
                assert!(every > 0 || known == 0);
            }
        }
    }
}
