// SPDX-License-Identifier: Apache-2.0
use super::{super::message::made_up, *};

#[test]
fn runner_publishes_announce_expiry_before_a_replacement_can_hide_it() {
    use super::super::run::before_frame;
    let mut net = Net::new(300, 0, 0);
    net.run(30);
    let State::Locked(source) = net.state() else {
        panic!("not locked")
    };
    let now = net.now + 101 * MS;
    let (_, at, every) = net.follower.announce.as_mut().unwrap();
    *at = now - MISSED * *every;
    assert_eq!(net.follower.deadline(now - 1), now);
    let path = [[net.grandmaster; 8], SWITCH.clock];
    let announce = made_up::announce(SWITCH, net.grandmaster, &path);
    let arrival = Arrival {
        stamp: Net::card(now),
        local: now,
    };
    let mut published = None;
    before_frame(
        &mut net.follower,
        now,
        now,
        |follower, now| {
            published = Some(follower.state(now).0);
        },
        |follower| follower.receive(&announce, arrival, now),
    );
    assert_eq!(published, Some(State::Holding(source)));
    assert_eq!(net.follower.state(now).0, State::Locked(source));
    assert_eq!(net.follower.status().unlocks, 1);
}

const MS: u64 = 1_000_000;
const OWN: Port = Port {
    clock: [1; 8],
    number: 1,
};
const SWITCH: Port = Port {
    clock: [2; 8],
    number: 4,
};
const AHEAD: i128 = 1_800_000_000_000_000_000;

const SETTINGS: Settings = Settings {
    max_error_ns: 2_000,
    stamp_error_ns: 50,
    most_delay_ns: 800,
};

/// A switch beside us, with a clock of its own, and a grandmaster behind it. Our time stamps are
/// of a card that runs at another speed than the local clock.
struct Net {
    follower: Follower,
    now: u64,
    way: u64,
    /// Of the grandmaster against ours.
    ppb: i128,
    ahead: i128,
    grandmaster: u8,
    jumps: u16,
    /// Time stamps are off by up to this, both ways.
    noise: u64,
    random: u64,
    speaks: bool,
    announces: bool,
    sequence: u16,
    worst: f64,
    locked: u64,
    turns: u64,
}

impl Net {
    fn new(way: u64, ppb: i128, noise: u64) -> Self {
        Self {
            follower: Follower::new(OWN, SETTINGS, 60_000),
            now: 100 * SECOND,
            way,
            ppb,
            ahead: AHEAD,
            grandmaster: 0xa0,
            jumps: 0,
            noise,
            random: 7,
            speaks: true,
            announces: true,
            sequence: 0,
            worst: 0.0,
            locked: 0,
            turns: 0,
        }
    }

    fn stamped(&mut self, at: u64) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        at + self.random % (self.noise + 1) - self.noise / 2
    }

    /// The clock of our network card.
    fn card(at: u64) -> u64 {
        at + at / 20_000 + 77
    }

    /// That of the switch.
    fn switch(at: u64) -> u64 {
        at - at / 30_000 + 5 * SECOND
    }

    fn network(&self, at: u64) -> u64 {
        (i128::from(at) + self.ahead + i128::from(at) * self.ppb / 1_000_000_000) as u64
    }

    fn give(&mut self, bytes: &[u8], at: u64) -> Option<[u8; PEER_BYTES]> {
        let seen = self.stamped(at);
        let arrival = Arrival {
            stamp: Self::card(seen),
            local: seen,
        };
        self.follower.receive(bytes, arrival, at + 20_000)
    }

    /// 125 ms.
    fn turn(&mut self) {
        self.now += 125 * MS;
        let now = self.now;
        if let Some(asked) = self.follower.ask(now, |_| false) {
            let sent = now + 3_000;
            let stamp = self.stamped(sent);
            assert_eq!(self.follower.sent(&asked, Self::card(stamp)), None);
            if self.speaks {
                let question = Message::read(&asked).unwrap();
                let (arrived, left) = (sent + self.way, sent + self.way + 2 * MS);
                let one = answer(SWITCH, &question, Self::switch(arrived));
                self.give(&one, left + self.way);
                let two = answer_follow_up(SWITCH, &question, Self::switch(left));
                self.give(&two, left + self.way + 50_000);
            }
        }
        if self.speaks {
            if self.announces && self.sequence.is_multiple_of(8) {
                let path = [[self.grandmaster; 8], SWITCH.clock];
                let bytes = made_up::announce(SWITCH, self.grandmaster, &path);
                self.give(&bytes, now + 5 * MS);
            }
            let left = now + 6 * MS;
            // The time is that of the grandmaster, and the way to the switch the correction.
            let time = self.network(left) - 4_321;
            let extra = (0, self.jumps);
            let sequence = self.sequence;
            self.give(&made_up::sync(SWITCH, sequence), left + self.way);
            let bytes = made_up::follow_up(SWITCH, sequence, time, 4_321, extra);
            self.give(&bytes, left + self.way + 80_000);
        }
        self.sequence = self.sequence.wrapping_add(1);
        let at = now + 100 * MS;
        let (state, mapping) = self.follower.state(at);
        self.turns += 1;
        if let (State::Locked(_), Some(mapping)) = (state, mapping) {
            let given = i128::from(at) + i128::from(mapping.offset);
            let off = (given - i128::from(self.network(at))).unsigned_abs() as u64;
            assert!(off <= mapping.error, "off by {off}, says {}", mapping.error);
            self.worst = self.worst.max(off as f64);
            self.locked += 1;
        }
    }

    fn run(&mut self, seconds: u64) {
        (0..seconds * 8).for_each(|_| self.turn());
    }

    fn state(&mut self) -> State {
        self.follower.state(self.now + 100 * MS).0
    }
}

#[test]
fn it_locks_to_the_time_of_the_grandmaster_and_never_claims_too_much() {
    for (way, ppb, noise) in [(300, 0, 0), (700, 90_000, 40), (50, -90_000, 80)] {
        let mut net = Net::new(way, ppb, noise);
        net.run(8);
        assert!(matches!(net.state(), State::Locked(_)), "{:?}", net.state());
        (net.worst, net.locked, net.turns) = (0.0, 0, 0);
        net.run(120);
        let error = net.follower.state(net.now + 100 * MS).1.unwrap().error;
        println!(
            "{way} {ppb} {noise}: at most {} ns off, says {error}",
            net.worst
        );
        assert_eq!(net.locked, net.turns);
        assert!(net.worst < 100.0);
        let State::Locked(source) = net.state() else {
            panic!("locked")
        };
        assert_eq!(source.domain.profile, Profile::Gptp8021As);
        assert_eq!(source.domain.grandmaster, [0xa0; 8]);
        let status = net.follower.status();
        assert_eq!((status.locks, status.unlocks), (1, 0));
        assert_eq!(status.announce.unwrap().path_length, 2);
    }
}

#[test]
fn a_neighbour_that_is_too_far_away_gives_no_time() {
    let mut net = Net::new(4_000, 0, 0);
    net.run(60);
    assert_eq!((net.state(), net.locked), (State::Searching, 0));
    let neighbour = net.follower.status().neighbour.unwrap();
    assert!(!neighbour.is_capable && neighbour.delay_ns.abs_diff(4_000) < 5);
}

#[test]
fn a_question_is_answered_with_the_times_of_our_own_clock() {
    let mut net = Net::new(300, 0, 0);
    let asked = super::super::message::question(SWITCH, 513);
    let arrival = Arrival {
        stamp: 5_000,
        local: 7,
    };
    let bytes = net.follower.receive(&asked, arrival, 8).unwrap();
    let reply = Message::read(&bytes).unwrap();
    let (arrived, to) = (5_000, SWITCH);
    assert_eq!((reply.from, reply.sequence), (OWN, 513));
    assert_eq!(reply.body, Body::Answer { arrived, to });
    let after = net.follower.sent(&bytes, 9_000).unwrap();
    let after = Message::read(&after).unwrap();
    let left = 9_000;
    assert_eq!(
        (after.sequence, after.body),
        (513, Body::AnswerFollowUp { left, to })
    );
}

#[test]
fn unmatched_follow_up_cannot_reset_a_live_clock() {
    let mut net = Net::new(300, 0, 0);
    net.run(8);
    let before = net.state();
    assert!(matches!(before, State::Locked(_)));
    let at = net.now + 110 * MS;
    net.give(
        &made_up::follow_up(SWITCH, net.sequence, net.network(at), 0, (0, 10)),
        at,
    );
    assert_eq!(net.state(), before);
}

#[test]
fn unusable_samples_do_not_extend_the_actual_sync_deadline() {
    let mut net = Net::new(300, 0, 0);
    net.run(8);
    let State::Locked(source) = net.state() else {
        panic!("not locked")
    };
    let deadline = net.follower.deadline(net.now + 100 * MS);
    for (sequence, ms) in [(1, 125), (2, 250)] {
        let at = net.now + ms * MS;
        net.give(&made_up::sync(SWITCH, sequence), at);
        net.give(
            &made_up::follow_up(SWITCH, sequence, u64::MAX, 0, (0, 0)),
            at + 100_000,
        );
    }
    assert_eq!(net.follower.deadline(net.now + 300 * MS), deadline);
    assert_eq!(net.follower.state(deadline - 1).0, State::Locked(source));
    assert_eq!(net.follower.state(deadline).0, State::Holding(source));
}

#[test]
fn a_link_break_immediately_disqualifies_its_peer_but_keeps_holdover() {
    let mut net = Net::new(300, 0, 0);
    net.run(8);
    let State::Locked(source) = net.state() else {
        panic!("not locked")
    };
    let at = net.now + 110 * MS;
    net.give(&made_up::sync(SWITCH, 7), at);
    assert!(net.follower.sync.is_some());
    net.follower.begin_link_anew();
    assert!(net.follower.sync.is_none());
    assert_eq!(net.follower.status().link, Link::NoAnswer);
    assert_eq!(net.follower.state(at).0, State::Holding(source));
}

#[test]
fn silence_is_held_for_a_while_and_then_it_is_lost_and_comes_back_as_a_new_time() {
    let mut net = Net::new(300, 20_000, 0);
    net.run(60);
    let State::Locked(first) = net.state() else {
        panic!("locked")
    };
    net.speaks = false;
    net.run(1);
    assert!(matches!(net.state(), State::Holding(source) if source == first));
    // It comes back in time, and all goes on as before.
    net.run(9);
    net.speaks = true;
    net.run(8);
    assert_eq!(net.state(), State::Locked(first));
    net.speaks = false;
    net.run(40);
    assert_eq!(net.state(), State::Lost);
    net.speaks = true;
    net.run(8);
    let State::Locked(second) = net.state() else {
        panic!("locked again")
    };
    assert_ne!(second.domain.time_base, first.domain.time_base);
    let status = net.follower.status();
    assert_eq!((status.locks, status.unlocks), (3, 2));
}

#[test]
fn without_announcements_for_a_moment_the_same_time_goes_on() {
    let mut net = Net::new(300, 20_000, 0);
    net.run(30);
    let before = net.state();
    net.announces = false;
    net.run(6);
    assert!(
        matches!((net.state(), before), (State::Holding(now), State::Locked(then)) if now == then)
    );
    net.announces = true;
    net.run(3);
    assert_eq!(net.state(), before);
}

#[test]
fn a_flood_of_questions_gets_few_answers() {
    let mut net = Net::new(300, 0, 0);
    let mut answers = 0;
    for turn in 0..100_000_u64 {
        let at = 100 * SECOND + turn * 20_000;
        let asked = super::super::message::question(SWITCH, turn as u16);
        let arrival = Arrival {
            stamp: at,
            local: at,
        };
        answers += u32::from(net.follower.receive(&asked, arrival, at).is_some());
    }
    // In two seconds.
    assert!((20..=30).contains(&answers), "{answers}");
}

#[test]
fn a_jump_and_another_grandmaster_are_a_new_time() {
    for is_told in [true, false] {
        let mut net = Net::new(300, 0, 0);
        net.run(30);
        let State::Locked(first) = net.state() else {
            panic!("locked")
        };
        // Half a second ahead. A good master says so, and if not, it is found out.
        net.ahead += 500 * i128::from(MS);
        net.jumps += u16::from(is_told);
        net.run(8);
        let State::Locked(second) = net.state() else {
            panic!("{is_told}")
        };
        assert_ne!(second.domain.time_base, first.domain.time_base);
        net.grandmaster = 0xb0;
        net.ahead += 12_345;
        net.run(8);
        let State::Locked(third) = net.state() else {
            panic!("the other one")
        };
        assert_eq!(third.domain.grandmaster, [0xb0; 8]);
        assert_ne!(third.domain.time_base, second.domain.time_base);
    }
}

#[test]
fn what_strangers_and_circles_send_changes_nothing() {
    let mut net = Net::new(300, 0, 0);
    net.run(30);
    let before = net.state();
    let stranger = Port {
        clock: [9; 8],
        number: 1,
    };
    let now = net.now + 110 * MS;
    let arrival = Arrival {
        stamp: Net::card(now),
        local: now,
    };
    for bytes in [
        made_up::announce(stranger, 0xcc, &[[0xcc; 8]]),
        made_up::announce(SWITCH, 0xcc, &[[0xcc; 8], OWN.clock, SWITCH.clock]),
        made_up::announce(SWITCH, 1, &[]),
        // Our own clock could be behind the end of what is looked at.
        made_up::announce(SWITCH, 0xcc, &[[0xcc; 8]; 17]),
        made_up::sync(stranger, 5),
        made_up::follow_up(stranger, 5, 1, 0, (0, 9)),
    ] {
        assert_eq!(net.follower.receive(&bytes, arrival, now), None);
    }
    assert_eq!(net.state(), before);
    net.run(10);
    assert_eq!(net.state(), before);
    // Right behind each message of the neighbour, and with its number.
    for _ in 0..80 {
        let sequence = net.sequence;
        net.turn();
        let at = net.now + 6 * MS + 40_000;
        let late = Arrival {
            stamp: Net::card(at),
            local: at,
        };
        for bytes in [
            made_up::sync(SWITCH, sequence.wrapping_add(1)),
            made_up::sync(stranger, sequence.wrapping_add(1)),
            made_up::follow_up(stranger, sequence.wrapping_add(1), 7, 0, (0, 9)),
        ] {
            net.follower.receive(&bytes, late, at + 20_000);
        }
        assert_eq!(net.state(), before);
    }
}
