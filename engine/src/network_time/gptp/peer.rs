// SPDX-License-Identifier: Apache-2.0
//! How far the neighbour is, and whether it belongs to the network of the clock.
//!
//! This side asks once a second. The neighbour says when the question arrived and when its
//! answer left, by its own clock, which runs at another speed. From answers some seconds apart
//! that speed is learned.

use super::{
    super::message::Port,
    message::{question, Body, Message, PEER_BYTES},
};
use std::collections::VecDeque;

const SECOND: u64 = 1_000_000_000;
/// So long after the last question.
const ASK_EVERY: u64 = SECOND;
/// So many questions in a row may stay without an answer. With one more, the neighbour is gone.
const LOST: u8 = 3;
/// So many good answers in a row, and it belongs to the network.
const PROVED: u8 = 2;
/// If two neighbours answer, there is a switch between them that does not take part. After so many
/// questions in a row, this side stops asking for so long, as the standard wants.
const CROWDED: u8 = 3;
const CROWDED_FOR: u64 = 300 * SECOND;
/// Answers that are kept to learn the speed, and the distances of which the middle one counts.
const KEPT: usize = 8;
/// No clock is further off than this, in parts of a billion: 100 of a million on each side, as the
/// standard allows, and as much again for time stamps that are not exact.
const MOST_RATE_PPB: i128 = 400_000;

/// Our times for one question. All are of one clock, that of the time stamps.
#[derive(Clone, Copy, Default)]
struct Open {
    sequence: u16,
    sent: Option<u64>,
    /// When the answer came, from whom, and what it says.
    came: Option<(u64, Port, i128)>,
    left: Option<(Port, i128)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Neighbour {
    /// Identity and port number.
    pub clock: [u8; 8],
    pub port: u16,
    /// The time that a message needs to it, in ns of our clock. Can be a little below 0 if time
    /// stamps are not exact.
    pub delay_ns: i64,
    /// By how much its clock runs faster than ours, in parts of a billion.
    pub rate_ppb: i64,
    /// `false`: too far away, or not proved yet. Then its time must not be used, and nothing be
    /// reserved.
    pub is_capable: bool,
}

/// Whether this port belongs to a network of gPTP (`asCapable`), and if not, why. It can be true
/// without a grandmaster. Only then may anything be reserved.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Link {
    /// Nobody answers: the switch or the other device does not know gPTP, or nothing is there.
    #[default]
    NoAnswer,
    /// It answers, and is not proved yet. That takes some seconds.
    Proving,
    /// It is further away than a cable can be, or what it says is impossible, with a `delay_ns`
    /// far below 0. An ordinary switch lies between, or one of both sides has no exact time stamps.
    TooFar {
        delay_ns: i64,
    },
    /// Several answer, so an ordinary switch lies between. It is asked again after five minutes.
    Several,
    /// The network card is gone. If it comes back, or another one in its place, the follower needs
    /// a new socket.
    NoCard,
    Capable,
}

pub(super) struct Peer {
    own: Port,
    /// The largest distance at which the neighbour is the next device and nothing lies between.
    most_delay_ns: i64,
    /// The least that can be measured, a little below 0: both ends have their errors.
    least_delay_ns: i64,
    sequence: u16,
    ask_at: u64,
    open: Option<Open>,
    unanswered: u8,
    good: u8,
    /// Its time and ours of the last answers.
    kept: VecDeque<(i128, u64)>,
    delays: VecDeque<i64>,
    neighbour: Option<Neighbour>,
    /// Who answered the last question: the first one, and whether others did too.
    answered: Option<[u8; 8]>,
    is_several: bool,
    /// Questions in a row that several answered.
    crowded: u8,
    is_crowded: bool,
    /// Exchanges in a row that cannot be true.
    odd: u8,
}

impl Peer {
    /// `sequence` is any number. 800 ns is the usual `most_delay_ns` for copper. A time stamp can
    /// be off by `unsure_ns`.
    pub(super) fn new(own: Port, most_delay_ns: i64, unsure_ns: u64, sequence: u16) -> Self {
        Self {
            own,
            most_delay_ns,
            // Four time stamps go into it, and then it is halved.
            least_delay_ns: -i64::try_from(2 * unsure_ns).unwrap_or(i64::MAX),
            sequence,
            ask_at: 0,
            open: None,
            unanswered: 0,
            good: 0,
            kept: VecDeque::with_capacity(KEPT + 1),
            delays: VecDeque::with_capacity(KEPT + 1),
            neighbour: None,
            answered: None,
            is_several: false,
            crowded: 0,
            is_crowded: false,
            odd: 0,
        }
    }

    pub(super) fn link(&self) -> Link {
        match self.neighbour {
            _ if self.is_crowded => Link::Several,
            None => Link::NoAnswer,
            Some(known) if known.is_capable => Link::Capable,
            Some(known) if !self.is_near(known.delay_ns, false) => Link::TooFar {
                delay_ns: known.delay_ns,
            },
            Some(_) => Link::Proving,
        }
    }

    /// Once it is near, it may be a little further away. That avoids changing back and forth.
    fn is_near(&self, delay_ns: i64, was_near: bool) -> bool {
        let more = if was_near { self.most_delay_ns / 8 } else { 0 };
        (self.least_delay_ns..=self.most_delay_ns + more).contains(&delay_ns)
    }

    /// The cable or the card was away. Perhaps it leads to somebody else now.
    pub(super) fn begin_anew(&mut self) {
        self.forget();
        self.open = None;
        self.unanswered = 0;
        self.answered = None;
        self.is_several = false;
        self.is_crowded = false;
        self.ask_at = 0;
        self.crowded = 0;
    }

    pub(super) fn ask_at(&self) -> u64 {
        self.ask_at
    }

    pub(super) fn neighbour(&self) -> Option<Neighbour> {
        self.neighbour
    }

    /// Whether this is the neighbour that is known.
    pub(super) fn is_from(neighbour: &Neighbour, port: Port) -> bool {
        (neighbour.clock, neighbour.port) == (port.clock, port.number)
    }

    fn forget(&mut self) {
        self.good = 0;
        self.odd = 0;
        self.kept.clear();
        self.delays.clear();
        self.neighbour = None;
    }

    /// The next question, if it is time for it. Say when it went out with [`sent`](Self::sent).
    #[cfg(test)]
    pub(super) fn ask(&mut self, now: u64) -> Option<[u8; PEER_BYTES]> {
        self.ask_avoiding(now, |_| false)
    }

    /// Skip the bounded set of payloads whose transmit timestamps are still ambiguous, without
    /// counting those sequence numbers as unanswered exchanges.
    pub(super) fn ask_avoiding(
        &mut self,
        now: u64,
        mut ambiguous: impl FnMut(&[u8; PEER_BYTES]) -> bool,
    ) -> Option<[u8; PEER_BYTES]> {
        if now < self.ask_at {
            return None;
        }
        if self.open.take().is_some() {
            self.unanswered = self.unanswered.saturating_add(1);
            let known = self.neighbour.map(|known| known.clock);
            // If only another one answered, the cable leads to that one now.
            let is_other = !self.is_several && self.answered.is_some() && self.answered != known;
            if self.unanswered > LOST || known.is_some() && is_other {
                self.forget();
            }
        }
        self.crowded = match std::mem::take(&mut self.is_several) {
            true => self.crowded + 1,
            false => 0,
        };
        self.answered = None;
        self.is_crowded = self.crowded >= CROWDED;
        if self.is_crowded {
            self.forget();
            self.unanswered = 0;
            self.crowded = 0;
            self.ask_at = now.saturating_add(CROWDED_FOR);
            return None;
        }
        self.ask_at = now + ASK_EVERY;
        let frame = loop {
            self.sequence = self.sequence.wrapping_add(1);
            let frame = question(self.own, self.sequence);
            if !ambiguous(&frame) {
                break frame;
            }
        };
        self.open = Some(Open {
            sequence: self.sequence,
            ..Open::default()
        });
        Some(frame)
    }

    /// Can come after the answer: the time of a sent frame is fetched later.
    pub(super) fn sent(&mut self, sequence: u16, at: u64) {
        if let Some(open) = self.open_for(sequence) {
            open.sent = Some(at);
        }
        self.finish();
    }

    fn open_for(&mut self, sequence: u16) -> Option<&mut Open> {
        self.open.as_mut().filter(|open| open.sequence == sequence)
    }

    /// An answer to us, and the message after it. `now` is when it came.
    pub(super) fn receive(&mut self, message: &Message, now: u64) {
        let to = match message.body {
            Body::Answer { to, .. } | Body::AnswerFollowUp { to, .. } => to,
            _ => return,
        };
        // Our own frames can come back, for example at a loop in the network.
        if to != self.own || message.from.clock == self.own.clock {
            return;
        }
        let from = message.from;
        if message.sequence == self.sequence && !self.is_crowded {
            // Also once all is known: the other answer can come later.
            let first = *self.answered.get_or_insert(from.clock);
            self.is_several |= first != from.clock;
        }
        let known = self.neighbour;
        if known.is_some_and(|known| !Self::is_from(&known, from)) {
            // The one that is known counts as long as it answers.
            return;
        }
        let Some(open) = self.open_for(message.sequence) else {
            return;
        };
        let first = open
            .came
            .map(|came| came.1)
            .or(open.left.map(|left| left.0));
        if first.is_some_and(|first| first != from) {
            return;
        }
        match message.body {
            Body::Answer { arrived, .. } if open.came.is_none() => {
                open.came = Some((now, from, arrived));
            }
            Body::AnswerFollowUp { left, .. } if open.left.is_none() => {
                open.left = Some((from, left));
            }
            _ => return,
        }
        self.finish();
    }

    /// Once all four times are here.
    fn finish(&mut self) {
        let Some(Open {
            sent: Some(sent),
            came: Some((came, port, arrived)),
            left: Some((_, left)),
            ..
        }) = self.open
        else {
            return;
        };
        self.open = None;
        self.unanswered = 0;
        // A time stamp can be wrong once, and says nothing then. If it happens again, one of both
        // clocks was set.
        let is_possible = left >= arrived && came >= sent;
        if !is_possible || !self.is_steady(left, came) {
            self.odd += 1;
            if self.odd == 1 && self.neighbour.is_some() {
                return;
            }
            self.forget();
        }
        self.odd = 0;
        self.kept.push_back((left, came));
        if self.kept.len() > KEPT {
            self.kept.pop_front();
        }
        let rate_ppb = self.rate_ppb();
        // By its clock, it held the question for so long. In our time:
        let held = left - arrived;
        let held = held - held * i128::from(rate_ppb) / 1_000_000_000;
        let whole = i128::from(came) - i128::from(sent);
        let delay = i64::try_from((whole - held).div_euclid(2)).unwrap_or(i64::MAX);
        self.delays.push_back(delay);
        if self.delays.len() > KEPT {
            self.delays.pop_front();
        }
        let mut sorted: [i64; KEPT] = [i64::MAX; KEPT];
        for (to, delay) in sorted.iter_mut().zip(&self.delays) {
            *to = *delay;
        }
        sorted.sort_unstable();
        // The middle one: a single one that waited somewhere says nothing.
        let Some(middle) = self.delays.len().checked_sub(1).map(|last| last / 2) else {
            return;
        };
        let delay_ns = sorted[middle];
        let was_near = self.neighbour.is_some_and(|known| known.is_capable);
        let is_near = is_possible && self.is_near(delay_ns, was_near);
        self.good = match is_near {
            true => self.good.saturating_add(1),
            false => 0,
        };
        self.neighbour = Some(Neighbour {
            clock: port.clock,
            port: port.number,
            delay_ns,
            rate_ppb,
            is_capable: self.good >= PROVED,
        });
    }

    /// Whether both clocks went on as before, as far as two clocks can.
    fn is_steady(&self, left: i128, came: u64) -> bool {
        let Some(&(before, then)) = self.kept.back() else {
            return true;
        };
        let (theirs, ours) = (left - before, i128::from(came) - i128::from(then));
        // One message can be late by a little, whatever the time between them.
        const LATE: i128 = 1_000_000;
        ours > 0 && (theirs - ours).abs() <= ours * MOST_RATE_PPB / 1_000_000_000 + LATE
    }

    /// Over the longest time that is known.
    fn rate_ppb(&self) -> i64 {
        let (Some(first), Some(last)) = (self.kept.front(), self.kept.back()) else {
            return 0;
        };
        let ours = i128::from(last.1) - i128::from(first.1);
        if ours <= 0 {
            return 0;
        }
        let gained = (last.0 - first.0 - ours) * 1_000_000_000 / ours;
        gained.clamp(-MOST_RATE_PPB, MOST_RATE_PPB) as i64
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::message::{answer, answer_follow_up},
        *,
    };

    const OWN: Port = Port {
        clock: [1; 8],
        number: 1,
    };
    const SWITCH: Port = Port {
        clock: [2; 8],
        number: 4,
    };

    /// A neighbour whose clock counts from anywhere and runs at another speed.
    #[derive(Clone, Copy)]
    struct Switch {
        port: Port,
        ahead: i128,
        ppb: i128,
        way: u64,
        holds: u64,
    }

    impl Switch {
        fn clock(&self, at: u64) -> u64 {
            let at = i128::from(at);
            (at + self.ahead + at * self.ppb / 1_000_000_000) as u64
        }

        /// Its two messages, and when they arrive.
        fn answers(&self, asked: &[u8], sent: u64) -> (u64, [Message; 2]) {
            let asked = Message::read(asked).unwrap();
            let arrived = sent + self.way;
            let left = arrived + self.holds;
            let answers = [
                answer(self.port, &asked, self.clock(arrived)),
                answer_follow_up(self.port, &asked, self.clock(left)),
            ];
            let read = answers.map(|bytes| Message::read(&bytes).unwrap());
            (left + self.way, read)
        }
    }

    const USUAL: Switch = Switch {
        port: SWITCH,
        ahead: 7_000_000_000_000,
        ppb: 80_000,
        way: 350,
        holds: 3_000_000,
    };

    fn exchange(peer: &mut Peer, switch: &Switch, now: u64) {
        let asked = peer.ask(now).unwrap();
        let sent = now + 5_000;
        let (came, [answer, follow_up]) = switch.answers(&asked, sent);
        peer.receive(&answer, came);
        // The time of our own frame is often fetched only now.
        peer.sent(peer.sequence, sent);
        peer.receive(&follow_up, came + 100_000);
    }

    fn after(switch: &Switch, seconds: u64) -> Peer {
        let mut peer = Peer::new(OWN, 800, 20, u16::MAX - 2);
        for second in 1..=seconds {
            exchange(&mut peer, switch, second * SECOND);
        }
        peer
    }

    #[test]
    fn the_distance_and_the_speed_are_found_although_the_clocks_differ() {
        for ppb in [0, 80_000, -100_000] {
            for way in [50, 350, 780] {
                let switch = Switch { ppb, way, ..USUAL };
                let found = after(&switch, 12).neighbour().unwrap();
                assert!(Peer::is_from(&found, SWITCH));
                assert!(found.delay_ns.abs_diff(way as i64) <= 2, "{found:?}");
                assert!((i128::from(found.rate_ppb) - ppb).abs() <= 2, "{found:?}");
                assert!(found.is_capable);
            }
        }
    }

    #[test]
    fn it_has_to_be_proved_first_and_what_is_far_away_never_is() {
        let one = after(&Switch { ppb: 0, ..USUAL }, 1).neighbour().unwrap();
        assert!(!one.is_capable);
        assert_eq!(Peer::new(OWN, 800, 20, 0).link(), Link::NoAnswer);
        let near = Switch { ppb: 0, ..USUAL };
        assert_eq!(after(&near, 1).link(), Link::Proving);
        assert_eq!(after(&near, 2).link(), Link::Capable);
        // An ordinary switch lies between, or the time stamps are made by a program.
        let far = after(
            &Switch {
                way: 5_000,
                ..USUAL
            },
            12,
        )
        .neighbour()
        .unwrap();
        assert!(!far.is_capable && far.delay_ns.abs_diff(5_000) <= 2);
        let delay_ns = far.delay_ns;
        let switch = Switch {
            way: 5_000,
            ..USUAL
        };
        assert_eq!(after(&switch, 12).link(), Link::TooFar { delay_ns });
    }

    /// It says that it held the question for far longer than the answer took.
    #[test]
    fn a_neighbour_with_impossible_times_is_not_near() {
        let mut peer = Peer::new(OWN, 800, 20, 0);
        for second in 1..20 {
            let now = second * SECOND;
            let asked = Message::read(&peer.ask(now).unwrap()).unwrap();
            peer.sent(peer.sequence, now);
            let one = answer(SWITCH, &asked, now);
            let two = answer_follow_up(SWITCH, &asked, now + SECOND / 2);
            peer.receive(&Message::read(&one).unwrap(), now + 1_000);
            peer.receive(&Message::read(&two).unwrap(), now + 2_000);
            assert_ne!(peer.link(), Link::Capable);
        }
        assert!(matches!(peer.link(), Link::TooFar { delay_ns } if delay_ns < -200_000_000));
    }

    /// At the edge, it does not change back and forth with each answer.
    #[test]
    fn once_it_is_near_it_may_be_a_little_further_away() {
        let at = |way: u64| Switch { way, ..USUAL };
        let mut peer = after(&at(790), 12);
        for second in 13..60 {
            exchange(&mut peer, &at(780 + second % 40), second * SECOND);
            assert_eq!(peer.link(), Link::Capable);
        }
        (60..70).for_each(|second| exchange(&mut peer, &at(950), second * SECOND));
        assert!(matches!(peer.link(), Link::TooFar { .. }));
    }

    #[test]
    fn one_time_stamp_that_is_wrong_changes_nothing() {
        for late in [5_000_000, 900_000_000] {
            let mut peer = after(&USUAL, 12);
            let asked = peer.ask(13 * SECOND).unwrap();
            let (came, [answer, follow_up]) = USUAL.answers(&asked, 13 * SECOND);
            peer.sent(peer.sequence, 13 * SECOND);
            peer.receive(&answer, came + late);
            peer.receive(&follow_up, came + late);
            assert_eq!(peer.link(), Link::Capable);
            exchange(&mut peer, &USUAL, 14 * SECOND);
            assert_eq!(peer.link(), Link::Capable);
        }
    }

    #[test]
    fn without_answers_it_is_gone_and_one_that_waited_changes_nothing() {
        let mut peer = after(&USUAL, 12);
        let late = Switch {
            way: 90_000,
            ..USUAL
        };
        exchange(&mut peer, &late, 13 * SECOND);
        assert!(peer.neighbour().unwrap().is_capable);
        for second in 14..=17 {
            assert!(peer.neighbour().is_some());
            peer.ask(second * SECOND).unwrap();
            assert_eq!(peer.ask(second * SECOND + 1), None, "once a second");
        }
        // The fourth without an answer.
        peer.ask(18 * SECOND).unwrap();
        assert_eq!(peer.neighbour(), None);
    }

    #[test]
    fn two_neighbours_at_once_end_the_asking_for_five_minutes() {
        let other = Port {
            clock: [3; 8],
            number: 1,
        };
        let other = Switch {
            port: other,
            ..USUAL
        };
        let both = |peer: &mut Peer, now: u64| {
            let asked = peer.ask(now).unwrap();
            peer.sent(peer.sequence, now);
            let (came, one) = USUAL.answers(&asked, now);
            let (_, two) = other.answers(&asked, now);
            // Whoever is first.
            for message in [two[0], one[0], one[1], two[1]] {
                peer.receive(&message, came);
            }
        };
        let mut peer = after(&USUAL, 12);
        // Once or twice can be somebody who only wants to disturb.
        both(&mut peer, 13 * SECOND);
        both(&mut peer, 14 * SECOND);
        exchange(&mut peer, &USUAL, 15 * SECOND);
        assert_eq!(peer.link(), Link::Capable);
        for second in 16..19 {
            both(&mut peer, second * SECOND);
            assert_eq!(peer.link(), Link::Capable);
        }
        assert_eq!(peer.ask(19 * SECOND), None);
        assert_eq!(peer.neighbour(), None);
        assert_eq!(peer.link(), Link::Several);
        assert_eq!(peer.ask(300 * SECOND), None);
        assert!(peer.ask(319 * SECOND).is_some());
        assert_eq!(peer.link(), Link::NoAnswer);
        // Then the cable is put somewhere else.
        for second in 320..323 {
            both(&mut peer, second * SECOND);
        }
        assert_eq!(peer.ask(323 * SECOND), None);
        peer.begin_anew();
        assert!(peer.ask(324 * SECOND).is_some());
    }

    #[test]
    fn answers_to_others_old_ones_and_our_own_frames_are_nothing() {
        let mut peer = after(&USUAL, 12);
        let known = peer.neighbour();
        let asked = peer.ask(13 * SECOND).unwrap();
        peer.sent(peer.sequence, 13 * SECOND);
        let (came, messages) = USUAL.answers(&asked, 13 * SECOND);
        for message in messages {
            for wrong in [
                Message {
                    sequence: message.sequence.wrapping_sub(1),
                    ..message
                },
                Message {
                    from: OWN,
                    ..message
                },
                Message {
                    body: match message.body {
                        Body::Answer { arrived, .. } => Body::Answer {
                            arrived,
                            to: SWITCH,
                        },
                        _ => Body::AnswerFollowUp {
                            left: 0,
                            to: SWITCH,
                        },
                    },
                    ..message
                },
            ] {
                peer.receive(&wrong, came);
            }
        }
        assert_eq!(peer.neighbour(), known);
        assert!(peer.open.is_some(), "the right one can still come");
    }

    #[test]
    fn if_a_clock_is_set_or_another_neighbour_comes_all_is_learned_anew() {
        for new in [
            Switch {
                ahead: USUAL.ahead + 5_000_000,
                ..USUAL
            },
            Switch { ahead: 0, ..USUAL },
            Switch {
                port: Port {
                    clock: [5; 8],
                    number: 1,
                },
                ..USUAL
            },
        ] {
            let mut peer = after(&USUAL, 12);
            exchange(&mut peer, &new, 13 * SECOND);
            // Once can be a mistake.
            assert!(Peer::is_from(&peer.neighbour().unwrap(), SWITCH));
            exchange(&mut peer, &new, 14 * SECOND);
            let first = peer.neighbour().unwrap();
            assert!(!first.is_capable, "{first:?}");
            for second in 15..27 {
                exchange(&mut peer, &new, second * SECOND);
            }
            let found = peer.neighbour().unwrap();
            assert!(found.is_capable && found.delay_ns.abs_diff(350) <= 2);
            assert!(Peer::is_from(&found, new.port));
        }
    }

    /// Whatever numbers arrive, nothing overflows and nothing is proved by nonsense.
    #[test]
    fn hostile_times_do_no_harm() {
        let most = i128::from(u64::MAX >> 16) * 1_000_000_000;
        for (arrived, left) in [(0, most), (most, 0), (0, 0), (most, most)] {
            let mut peer = Peer::new(OWN, 800, 20, 0);
            for second in 1..20 {
                peer.ask(second * SECOND).unwrap();
                peer.sent(peer.sequence, second * SECOND);
                for body in [
                    Body::Answer { arrived, to: OWN },
                    Body::AnswerFollowUp { left, to: OWN },
                ] {
                    let message = Message {
                        domain: 0,
                        from: SWITCH,
                        sequence: peer.sequence,
                        correction: i64::MIN,
                        interval: i8::MIN,
                        body,
                    };
                    peer.receive(&message, second * SECOND + 1_000_000);
                }
            }
            assert!(peer.neighbour().is_none_or(|found| !found.is_capable));
        }
    }
}
