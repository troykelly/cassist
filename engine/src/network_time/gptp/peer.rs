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
/// So many questions in a row without an answer, and the neighbour is gone.
const LOST: u8 = 3;
/// So many good answers in a row, and it belongs to the network.
const PROVED: u8 = 2;
/// If two neighbours answer, there is a switch between them that does not take part. Then this
/// side stops asking for so long, as the standard wants.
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
    /// It is further away than a cable can be. An ordinary switch lies between, or one of both
    /// sides has no exact time stamps.
    TooFar {
        delay_ns: i64,
    },
    /// Several answer, so an ordinary switch lies between. It is asked again after five minutes.
    Several,
    Capable,
}

pub(super) struct Peer {
    own: Port,
    /// The largest distance at which the neighbour is the next device and nothing lies between.
    most_delay_ns: i64,
    sequence: u16,
    ask_at: u64,
    open: Option<Open>,
    unanswered: u8,
    good: u8,
    /// Its time and ours of the last answers.
    kept: VecDeque<(i128, u64)>,
    delays: VecDeque<i64>,
    neighbour: Option<Neighbour>,
    is_crowded: bool,
}

impl Peer {
    /// `sequence` is any number. 800 ns is the usual `most_delay_ns` for copper.
    pub(super) fn new(own: Port, most_delay_ns: i64, sequence: u16) -> Self {
        Self {
            own,
            most_delay_ns,
            sequence,
            ask_at: 0,
            open: None,
            unanswered: 0,
            good: 0,
            kept: VecDeque::with_capacity(KEPT + 1),
            delays: VecDeque::with_capacity(KEPT + 1),
            neighbour: None,
            is_crowded: false,
        }
    }

    pub(super) fn link(&self) -> Link {
        match self.neighbour {
            _ if self.is_crowded => Link::Several,
            None => Link::NoAnswer,
            Some(known) if known.is_capable => Link::Capable,
            Some(known) if known.delay_ns > self.most_delay_ns => Link::TooFar {
                delay_ns: known.delay_ns,
            },
            Some(_) => Link::Proving,
        }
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
        self.kept.clear();
        self.delays.clear();
        self.neighbour = None;
    }

    /// The next question, if it is time for it. Say when it went out with [`sent`](Self::sent).
    pub(super) fn ask(&mut self, now: u64) -> Option<[u8; PEER_BYTES]> {
        if now < self.ask_at {
            return None;
        }
        if self.open.take().is_some() {
            self.unanswered = self.unanswered.saturating_add(1);
            if self.unanswered >= LOST {
                self.forget();
            }
        }
        self.ask_at = now + ASK_EVERY;
        self.is_crowded = false;
        self.sequence = self.sequence.wrapping_add(1);
        self.open = Some(Open {
            sequence: self.sequence,
            ..Open::default()
        });
        Some(question(self.own, self.sequence))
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
        let Some(open) = self.open_for(message.sequence) else {
            return;
        };
        let known = open
            .came
            .map(|came| came.1)
            .or(open.left.map(|left| left.0));
        if known.is_some_and(|known| known != from) {
            self.forget();
            self.open = None;
            self.unanswered = 0;
            self.ask_at = now.saturating_add(CROWDED_FOR);
            self.is_crowded = true;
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
        // Another neighbour, or its clock or ours was set.
        let is_same = self
            .neighbour
            .as_ref()
            .is_none_or(|known| Self::is_from(known, port));
        if !is_same || !self.is_steady(left, came) {
            self.forget();
        }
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
        let is_possible = held >= 0 && whole >= 0;
        if is_possible {
            self.delays.push_back(delay);
            if self.delays.len() > KEPT {
                self.delays.pop_front();
            }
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
        let is_near = is_possible && delay_ns <= self.most_delay_ns;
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
        let mut peer = Peer::new(OWN, 800, u16::MAX - 2);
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
        assert_eq!(Peer::new(OWN, 800, 0).link(), Link::NoAnswer);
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

    #[test]
    fn without_answers_it_is_gone_and_one_that_waited_changes_nothing() {
        let mut peer = after(&USUAL, 12);
        let late = Switch {
            way: 90_000,
            ..USUAL
        };
        exchange(&mut peer, &late, 13 * SECOND);
        assert!(peer.neighbour().unwrap().is_capable);
        for second in 14..=16 {
            assert!(peer.neighbour().is_some());
            peer.ask(second * SECOND).unwrap();
            assert_eq!(peer.ask(second * SECOND + 1), None, "once a second");
        }
        peer.ask(17 * SECOND).unwrap();
        assert_eq!(peer.neighbour(), None);
    }

    #[test]
    fn two_neighbours_at_once_end_the_asking_for_five_minutes() {
        let mut peer = after(&USUAL, 12);
        let asked = peer.ask(13 * SECOND).unwrap();
        let other = Port {
            clock: [3; 8],
            number: 1,
        };
        let (came, [one, _]) = USUAL.answers(&asked, 13 * SECOND);
        let (_, [two, _]) = Switch {
            port: other,
            ..USUAL
        }
        .answers(&asked, 13 * SECOND);
        peer.receive(&one, came);
        peer.receive(&two, came);
        assert_eq!(peer.neighbour(), None);
        assert_eq!(peer.link(), Link::Several);
        assert_eq!(peer.ask(300 * SECOND), None);
        assert!(peer.ask(314 * SECOND).is_some());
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
            let first = peer.neighbour().unwrap();
            assert!(!first.is_capable, "{first:?}");
            for second in 14..26 {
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
            let mut peer = Peer::new(OWN, 800, 0);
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
