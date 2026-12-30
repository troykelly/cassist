// SPDX-License-Identifier: Apache-2.0
//! The thread of a gPTP follower on a raw Ethernet socket.

use super::{
    super::{
        date,
        run::{End, Followed},
        Clock, REACH_NS,
    },
    follower::{Arrival, Follower, Settings, Status},
    message::{GROUP, PEER_BYTES, PROTOCOL},
    peer::Link,
};
use crate::io::RawTime;
use cassist_raw_ethernet::{Sent, Socket, Stamp};
use nix::sys::eventfd::{EfdFlags, EventFd};
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

const ETHERNET: usize = 14;
/// Enough for an announcement that passed 50 switches. A longer frame is lost, and none that is
/// needed is so long.
const FRAME: usize = 512;
/// More than a card makes of a short frame.
const OWN_FRAME: usize = 128;
/// The state is looked at so often, even if nothing arrives.
const TURN: Duration = Duration::from_millis(250);
/// The same while there is nothing to look at.
const IDLE: Duration = Duration::from_secs(1);
/// While the time of a frame of ours is awaited, it is looked for so often.
const FETCH: Duration = Duration::from_millis(1);
/// Then it is given up, and the exchange is worth nothing.
const FETCH_MOST_NS: u64 = 50_000_000;
const FETCH_BATCH: usize = 8;
const RETIRED_LIMIT: usize = 64;
const RETRY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
pub struct GptpSettings {
    /// Locked only while the error is not larger than this.
    pub max_error_ns: u64,
    /// Up to this distance the neighbour takes part. By the standard 800 ns for copper, which only
    /// time stamps of a network card can show. With those of the kernel, it must be far more, and
    /// then an ordinary switch in between is not noticed.
    pub most_delay_ns: u32,
}

/// By how much a time stamp of the kernel is off: a guess, not measured.
const STAMP_ERROR_NS: u64 = 5_000;

/// The latest status, for whoever asks. Never locked by the renderer.
pub(in super::super) type Shown = Arc<Mutex<Status>>;

pub(in super::super) fn shown(shown: &Shown) -> Status {
    *shown.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(in super::super) fn clear_shown(shown: &Shown) {
    let mut status = shown.lock().unwrap_or_else(PoisonError::into_inner);
    *status = Status {
        link: Link::NoCard,
        locks: status.locks,
        unlocks: status.unlocks,
        ..Status::default()
    };
}

/// `socket` is a fresh socket for the protocol of clocks, 0x88F7, used only by this follower.
/// Whoever opened it needed a right, and this does not.
pub(in super::super) fn follow(socket: Socket, settings: GptpSettings) -> io::Result<Clock> {
    let mut random = [0; 2];
    getrandom::fill(&mut random).map_err(|_| io::Error::other("local entropy unavailable"))?;
    let [a, b, c, d, e, f] = socket.mac();
    let own = super::super::message::Port {
        clock: [a, b, c, 0xff, 0xfe, d, e, f],
        number: 1,
    };
    let settings = Settings {
        max_error_ns: settings.max_error_ns,
        stamp_error_ns: STAMP_ERROR_NS,
        most_delay_ns: settings.most_delay_ns.into(),
    };
    let follower = Follower::new(own, settings, u16::from_ne_bytes(random));
    socket.join(GROUP)?;
    socket.set_stamps(false)?;
    let end = Arc::new(EventFd::from_flags(
        EfdFlags::EFD_CLOEXEC | EfdFlags::EFD_NONBLOCK,
    )?);
    let mut clock = Clock::new(REACH_NS);
    clock.end = Some(Arc::new(End::new(Arc::clone(&end))));
    let mut runner = Runner {
        socket,
        follower,
        pending: Pending::default(),
        deadline: u64::MAX,
        wait: Duration::MAX,
        is_gone: false,
    };
    let (shared, status) = (Arc::clone(&clock.shared), Shown::default());
    clock.gptp = Some(Arc::clone(&status));
    thread::Builder::new()
        .name("network-time".into())
        .spawn(move || {
            let shared = Followed(shared, Some(Arc::clone(&status)));
            let publish = |runner: &mut Runner, now| {
                let (state, mapping) = runner.follower.state(now);
                shared.0.publish(state, mapping);
                *status.lock().unwrap_or_else(PoisonError::into_inner) = runner.status();
                runner.deadline = runner.follower.deadline(now);
            };
            while end.read().is_err() {
                let failed = runner.turn(&publish).is_err();
                if failed {
                    // The network card can be gone for a while, or the cable be out.
                    runner.is_gone = true;
                    runner.follower.begin_link_anew();
                    runner.pending.abandon();
                }
                let now = RawTime::now().ns();
                publish(&mut runner, now);
                if failed {
                    // Do not delay an upcoming holdover expiry to retry the socket.
                    let until = Duration::from_nanos(runner.deadline.saturating_sub(now));
                    thread::sleep(RETRY.min(until));
                }
            }
        })?;
    Ok(clock)
}

struct Runner {
    socket: Socket,
    follower: Follower,
    pending: Pending,
    /// Deadline computed when the last state was published.
    deadline: u64,
    /// How long the socket waits, as it was told last.
    wait: Duration,
    /// The last frame could not be sent, because there is no card or no cable.
    is_gone: bool,
}

/// At most one peer-delay request and one response await timestamps. A response follow-up
/// needs no timestamp. With only one software TX stamp per send, consuming its completion
/// resolves the payload. Keep a bounded history of recent unresolved sends.
#[derive(Default)]
struct Pending {
    live: [Option<([u8; PEER_BYTES], u64)>; 2],
    retired: VecDeque<[u8; PEER_BYTES]>,
}

impl Pending {
    fn ask(&mut self, follower: &mut Follower, now: u64) -> Option<[u8; PEER_BYTES]> {
        if now < follower.ask_at() {
            return None;
        }
        self.expire(now);
        follower.ask(now, |question| self.retired.contains(question))
    }

    fn slot(bytes: &[u8]) -> Option<usize> {
        match bytes.first()? & 0x0f {
            2 => Some(0),
            3 => Some(1),
            _ => None,
        }
    }

    fn expire(&mut self, now: u64) {
        for index in 0..self.live.len() {
            if let Some((frame, _)) = self.live[index].take_if(|(_, expires)| now >= *expires) {
                self.retire(frame);
            }
        }
    }

    fn abandon(&mut self) {
        for (frame, _) in std::mem::take(&mut self.live).into_iter().flatten() {
            self.retire(frame);
        }
    }

    fn retire(&mut self, frame: [u8; PEER_BYTES]) {
        if self.retired.len() == RETIRED_LIMIT {
            self.retired.pop_front();
        }
        self.retired.push_back(frame);
    }

    fn complete(&mut self, bytes: &[u8], now: u64) -> bool {
        self.expire(now);
        let live = Self::slot(bytes).is_some_and(|index| {
            self.live[index]
                .take_if(|(sent, _)| bytes.starts_with(sent))
                .is_some()
        });
        if !live {
            if let Some(index) = self.retired.iter().position(|sent| bytes.starts_with(sent)) {
                self.retired.remove(index);
            }
        }
        live
    }

    fn sent(
        &mut self,
        frame: &[u8; PEER_BYTES],
        now: u64,
        send: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<bool> {
        self.expire(now);
        let index = Self::slot(frame);
        if index.is_some_and(|i| self.live[i].is_some() || self.retired.contains(frame)) {
            return Ok(false);
        }
        match send() {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => {
                if index.is_some() {
                    self.retire(*frame);
                }
                return Err(error);
            }
            Ok(()) => (),
        }
        if let Some(index) = index {
            self.live[index] = Some((*frame, now.saturating_add(FETCH_MOST_NS)));
        }
        Ok(true)
    }
}

/// `None` for a time stamp of the card, whose clock is not followed yet.
fn local(stamp: Stamp) -> io::Result<Option<u64>> {
    match stamp.card {
        true => Ok(None),
        false => date::local_of(stamp.ns),
    }
}

/// `None` means publish immediately; a zero socket timeout would wait forever.
fn receive_wait(now: u64, deadline: u64, ask_at: u64, has_transmit: bool) -> Option<Duration> {
    let remaining = deadline
        .min(ask_at)
        .checked_sub(now)
        .filter(|&ns| ns != 0)?;
    let most = if has_transmit {
        FETCH
    } else if deadline == u64::MAX {
        IDLE
    } else {
        TURN
    };
    Some(Duration::from_nanos(remaining).min(most))
}

pub(super) fn before_frame<T, R>(
    state: &mut T,
    now: u64,
    deadline: u64,
    publish: impl FnOnce(&mut T, u64),
    apply: impl FnOnce(&mut T) -> R,
) -> R {
    if now >= deadline {
        publish(state, now);
    }
    apply(state)
}

fn drain_transmits(
    frame: &mut [u8],
    mut next: impl FnMut(&mut [u8]) -> io::Result<Sent>,
    mut stamped: impl FnMut(&[u8], usize, Stamp) -> io::Result<()>,
) -> io::Result<()> {
    for _ in 0..FETCH_BATCH {
        match next(frame)? {
            Sent::Nothing => break,
            Sent::Unstamped => (),
            Sent::Stamped(length, stamp) => stamped(frame, length, stamp)?,
        }
    }
    Ok(())
}

impl Runner {
    fn status(&self) -> Status {
        let status = self.follower.status();
        match self.is_gone {
            true => Status {
                link: Link::NoCard,
                ..status
            },
            false => status,
        }
    }

    fn send(&mut self, message: &[u8; PEER_BYTES]) -> io::Result<()> {
        let now = RawTime::now().ns();
        // Up to the least length of a frame.
        let mut frame = [0; ETHERNET + PEER_BYTES];
        frame[..6].copy_from_slice(&GROUP);
        frame[6..12].copy_from_slice(&self.socket.mac());
        frame[12..14].copy_from_slice(&PROTOCOL.to_be_bytes());
        frame[ETHERNET..].copy_from_slice(message);
        if self
            .pending
            .sent(message, now, || self.socket.send(&frame))?
        {
            self.is_gone = false;
        }
        Ok(())
    }

    /// Drains a bounded batch so timestamp completions cannot starve receive or expiry.
    fn fetch(&mut self) -> io::Result<()> {
        // A completion can produce one response follow-up. Those sends do not need timestamps.
        let mut after = None;
        drain_transmits(
            &mut [0; OWN_FRAME],
            |frame| self.socket.sent_next(frame),
            |frame, length, stamp| {
                let Some(bytes) = frame.get(ETHERNET..length) else {
                    return Ok(());
                };
                let Some(at) = local(stamp)? else {
                    return Ok(());
                };
                if !self.pending.complete(bytes, RawTime::now().ns()) {
                    return Ok(());
                }
                after = self.follower.sent(bytes, at).or(after);
                Ok(())
            },
        )?;
        if let Some(after) = after {
            self.send(&after)?;
        }
        Ok(())
    }

    /// Waits for one message, and does what it asks for.
    fn turn(&mut self, publish: &impl Fn(&mut Self, u64)) -> io::Result<()> {
        let now = RawTime::now().ns();
        if now >= self.deadline {
            publish(self, now);
        }
        if let Some(question) = self.pending.ask(&mut self.follower, now) {
            self.send(&question)?;
            self.fetch()?;
        }
        let now = RawTime::now().ns();
        self.pending.expire(now);
        let Some(wait) = receive_wait(
            now,
            self.deadline,
            self.follower.ask_at(),
            self.pending.live.iter().any(Option::is_some),
        ) else {
            return Ok(());
        };
        if wait != self.wait {
            self.socket.set_timeout(wait)?;
            self.wait = wait;
        }
        let mut bytes = [0; FRAME];
        let received = self.socket.receive(&mut bytes)?;
        let now = RawTime::now().ns();
        if now >= self.deadline {
            publish(self, now);
        }
        self.fetch()?;
        // Without the time at which it came, a message is of no use.
        let Some((length, stamp)) = received.and_then(|of| Some((of.length, of.stamp?))) else {
            return Ok(());
        };
        if let Some(at) = local(stamp)? {
            let arrival = Arrival {
                stamp: at,
                local: at,
            };
            let now = RawTime::now().ns();
            let answer = before_frame(self, now, self.deadline, publish, |runner| {
                runner.follower.receive(&bytes[..length], arrival, now)
            });
            if let Some(answer) = answer {
                self.send(&answer)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            super::{message::Port, State},
            message::{answer, answer_follow_up, made_up, Body, Message},
        },
        *,
    };
    use std::time::Instant;

    #[test]
    fn unstamped_transmits_spend_the_same_batch_budget() {
        let mut remaining = FETCH_BATCH;
        let mut completions = 0;
        for expected in [0, 1] {
            drain_transmits(
                &mut [],
                |_| {
                    if remaining > 0 {
                        remaining -= 1;
                        Ok(Sent::Unstamped)
                    } else if expected == 1 {
                        remaining = FETCH_BATCH;
                        Ok(Sent::Stamped(0, Stamp { ns: 0, card: false }))
                    } else {
                        panic!("dequeued past the batch budget")
                    }
                },
                |_, _, _| {
                    completions += 1;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(completions, expected);
        }
    }

    #[test]
    fn silence_waits_only_until_the_next_deadline() {
        let deadline = 3 * (1_000_000_000 / 128);
        assert_eq!(
            receive_wait(0, deadline, 1_000_000_000, false),
            Some(Duration::from_nanos(deadline))
        );
        assert_eq!(
            receive_wait(deadline - 1, deadline, 1_000_000_000, true),
            Some(Duration::from_nanos(1))
        );
        assert_eq!(receive_wait(deadline, deadline, 1_000_000_000, false), None);
    }

    #[test]
    fn timestamps_complete_only_the_matching_successful_send() {
        use super::super::message::question;
        let port = Port {
            clock: [1; 8],
            number: 1,
        };
        let request = question(port, 1);
        let reply = answer(port, &Message::read(&request).unwrap(), 20);
        let another_reply = answer(port, &Message::read(&request).unwrap(), 21);
        let mut pending = Pending::default();
        assert!(!pending
            .sent(&request, 1, || Err(io::ErrorKind::WouldBlock.into()))
            .unwrap());
        assert!(!pending.complete(&request, 2));
        assert!(pending.sent(&request, 3, || Ok(())).unwrap());
        assert!(pending.sent(&reply, 4, || Ok(())).unwrap());
        assert!(!pending.complete(&another_reply, 5));
        assert!(pending.complete(&reply, 6));
        assert!(!pending.complete(&reply, 7));
        assert!(pending.complete(&request, 8));
        assert!(pending.sent(&reply, 9, || Ok(())).unwrap());
        assert!(!pending.complete(&reply, 9 + FETCH_MOST_NS));
    }

    #[test]
    fn an_unresolved_send_cannot_be_reused_on_the_same_socket() {
        use super::super::message::question;
        let port = Port {
            clock: [1; 8],
            number: 1,
        };
        for reset in [false, true] {
            let mut pending = Pending::default();
            let first = question(port, 1);
            assert!(pending.sent(&first, 0, || Ok(())).unwrap());
            if reset {
                pending.abandon();
            }
            assert!(!pending
                .sent(&first, FETCH_MOST_NS, || panic!("sent ambiguous bytes"))
                .unwrap());
            let second = question(port, 2);
            assert!(pending.sent(&second, FETCH_MOST_NS, || Ok(())).unwrap());
            assert!(!pending.complete(&first, FETCH_MOST_NS + 1));
            assert!(pending.complete(&second, FETCH_MOST_NS + 2));
        }
    }

    #[test]
    fn timestamped_sends_recover_after_sustained_loss() {
        use super::super::message::question;
        let port = Port {
            clock: [1; 8],
            number: 1,
        };
        const SECOND: u64 = 1_000_000_000;
        for (send_error, abandon) in [(false, false), (false, true), (true, false)] {
            let mut pending = Pending::default();
            for seq in 0..1000 {
                let request = question(port, seq);
                let result = pending.sent(&request, u64::from(seq) * SECOND, || {
                    if send_error {
                        Err(io::Error::other("link unavailable"))
                    } else {
                        Ok(())
                    }
                });
                if send_error {
                    assert!(result.is_err());
                } else {
                    assert!(result.unwrap());
                }
                if abandon {
                    pending.abandon();
                }
            }
            let now = 1000 * SECOND;
            let recent = question(port, 999);
            assert!(!pending
                .sent(&recent, now, || panic!("sent ambiguous bytes"))
                .unwrap());
            assert_eq!(pending.retired.len(), RETIRED_LIMIT);
            let fresh = question(port, 1000);
            assert!(pending.sent(&fresh, now, || Ok(())).unwrap());
            assert!(!pending.complete(&recent, now + 1));
            assert_eq!(pending.retired.len(), RETIRED_LIMIT - 1);
            assert!(pending.complete(&fresh, now + 2));
            let evicted = question(port, 0);
            assert!(pending.sent(&evicted, now + 3, || Ok(())).unwrap());
            assert!(pending.complete(&evicted, now + 4));
        }
    }

    #[test]
    fn retired_questions_do_not_break_capability_at_sequence_wrap() {
        const SECOND: u64 = 1_000_000_000;
        let own = Port {
            clock: [1; 8],
            number: 1,
        };
        let neighbour = Port {
            clock: [2; 8],
            number: 1,
        };
        let mut follower = Follower::new(
            own,
            Settings {
                max_error_ns: 1_000,
                stamp_error_ns: 10,
                most_delay_ns: 800,
            },
            u16::MAX,
        );
        let mut pending = Pending::default();
        let mut first = None;
        for second in 0..=u64::from(u16::MAX) + 5 {
            let now = second * SECOND;
            let frame = pending.ask(&mut follower, now).unwrap();
            let message = Message::read(&frame).unwrap();
            let sent = pending.sent(&frame, now, || Ok(())).unwrap();
            if second == 0 {
                first = Some(frame);
            }
            if second < RETIRED_LIMIT as u64 {
                assert!(sent);
                continue;
            }
            if second == u64::from(u16::MAX) + 1 && sent {
                assert_eq!(usize::from(message.sequence), RETIRED_LIMIT);
                assert!(!pending.complete(&first.unwrap(), now + 1));
            }
            if sent {
                assert!(pending.complete(&frame, now + 2));
                follower.sent(&frame, now);
                for (bytes, stamp) in [
                    (answer(neighbour, &message, now + 100), now + 300),
                    (answer_follow_up(neighbour, &message, now + 200), now + 400),
                ] {
                    follower.receive(
                        &bytes,
                        Arrival {
                            stamp,
                            local: stamp,
                        },
                        stamp,
                    );
                }
            }
            if second >= RETIRED_LIMIT as u64 + 8 {
                assert_eq!(follower.status().link, Link::Capable, "second {second}");
            }
        }
    }

    #[test]
    fn unwinding_a_follower_clears_published_capability() {
        let clock = Clock::new(REACH_NS);
        let status = Shown::default();
        assert!(std::panic::catch_unwind(|| {
            let _follower = Followed(Arc::clone(&clock.shared), Some(Arc::clone(&status)));
            let mut published = status.lock().unwrap();
            published.link = Link::Capable;
            published.locks = 1;
            panic!("synthetic follower failure");
        })
        .is_err());
        assert_eq!(
            shown(&status),
            Status {
                link: Link::NoCard,
                locks: 1,
                ..Status::default()
            }
        );
    }

    fn system(words: &str) {
        let mut words = words.split(' ');
        let mut command = std::process::Command::new(words.next().unwrap());
        assert!(command.args(words).status().unwrap().success());
    }

    #[test]
    #[ignore = "needs a private network"]
    fn private_network_follows_a_neighbour_over_a_real_socket() {
        follows_a_neighbour(None, false);
    }

    /// Its frames leave 5 ms after they were given to it, and so do their time stamps.
    #[test]
    #[ignore = "needs a private network"]
    fn private_network_a_card_that_sends_late_is_no_trouble() {
        follows_a_neighbour(Some("tc qdisc add dev here root netem delay 5ms"), false);
    }

    #[test]
    #[ignore = "needs a private network and a 75-second outage"]
    fn private_network_recovers_after_sustained_transmit_timestamp_loss() {
        follows_a_neighbour(None, true);
    }

    /// A made-up switch on the other end of a virtual cable. Its clock is that of this computer
    /// plus a constant, and its times are those of the kernel, as ours.
    fn follows_a_neighbour(before: Option<&str>, long_outage: bool) {
        const AHEAD: u64 = 1_800_000_000_000_000_000;
        let mut cards = std::process::Command::new("ip");
        let cards = cards.args(["-o", "link", "show", "up"]).output().unwrap();
        assert!(cards.status.success() && cards.stdout.is_empty());
        system("ip link add here type veth peer name there");
        system("ip link set here up");
        system("ip link set there up");
        before.into_iter().for_each(system);
        let settings = GptpSettings {
            max_error_ns: 1_000_000,
            most_delay_ns: 1_000_000,
        };
        let clock = Clock::follow_gptp(Socket::open("here", PROTOCOL).unwrap(), settings).unwrap();
        let open_peer = || {
            let switch = Socket::open("there", PROTOCOL).unwrap();
            switch.join(GROUP).unwrap();
            switch.set_stamps(false).unwrap();
            switch.set_timeout(Duration::from_millis(1)).unwrap();
            switch
        };
        let mut before_outage = if long_outage {
            let switch = open_peer();
            // Observe a real request so that the first request after the outage can
            // prove how many sequence numbers were spent while the peer was down.
            let end = Instant::now() + Duration::from_secs(5);
            let sequence = loop {
                assert!(Instant::now() < end, "no initial peer-delay request");
                let mut bytes = [0; FRAME];
                if let Some(received) = switch.receive(&mut bytes).unwrap() {
                    if let Some(message) = Message::read(&bytes[..received.length]) {
                        if message.body == Body::Question {
                            break message.sequence;
                        }
                    }
                }
            };
            // An AF_PACKET send on here can succeed without a TX timestamp while
            // its veth peer is down. Leave time for more than 64 such requests.
            // Do not carry a queued ENETDOWN into the recovery exchange.
            drop(switch);
            system("ip link set there down");
            thread::sleep(Duration::from_secs(75));
            system("ip link set there up");
            Some(sequence)
        } else {
            None
        };
        let switch = open_peer();
        let own = Port {
            clock: [2; 8],
            number: 4,
        };
        let send = |message: &[u8]| {
            let mac = switch.mac();
            let head = [&GROUP[..], &mac, &PROTOCOL.to_be_bytes()].concat();
            switch.send(&[&head, message].concat()).unwrap();
            // When it left.
            let end = Instant::now() + Duration::from_millis(50);
            let mut frame = [0; FRAME];
            while Instant::now() < end {
                if let Some((_, stamp)) = switch.sent(&mut frame).unwrap() {
                    return local(stamp).unwrap();
                }
            }
            None
        };
        let started = Instant::now();
        let (mut turn, mut good, mut asked_us, mut worst) = (0_u16, 0, 0, 0);
        let mut next = Instant::now();
        while good < 100 {
            assert!(
                started.elapsed() < Duration::from_secs(40),
                "{:?}",
                clock.state()
            );
            let mut bytes = [0; FRAME];
            if let Some(received) = switch.receive(&mut bytes).unwrap() {
                let message = Message::read(&bytes[..received.length]);
                let at = received.stamp.and_then(|stamp| local(stamp).unwrap());
                if let (Some(message), Some(at)) = (message, at) {
                    if message.body == Body::Question {
                        if let Some(sequence) = before_outage.take() {
                            assert!(
                                usize::from(message.sequence.wrapping_sub(sequence))
                                    > RETIRED_LIMIT + 1,
                                "too few peer-delay requests during the outage"
                            );
                        }
                        asked_us += 1;
                        if let Some(left) = send(&answer(own, &message, at + AHEAD)) {
                            send(&answer_follow_up(own, &message, left + AHEAD));
                        }
                    }
                }
            }
            if Instant::now() < next {
                continue;
            }
            next += Duration::from_millis(125);
            turn += 1;
            if turn % 8 == 1 {
                send(&made_up::announce(own, 0xa0, &[[0xa0; 8], own.clock]));
            }
            if let Some(left) = send(&made_up::sync(own, turn)) {
                let time = left + AHEAD;
                send(&made_up::follow_up(own, turn, time, 0, (0, 0)));
            }
            if let State::Locked(source) = clock.state() {
                let now = RawTime::now();
                let time = clock.network_at(now).unwrap();
                assert_eq!(source.domain.grandmaster, [0xa0; 8]);
                let off = time.ns.abs_diff(now.ns() + AHEAD);
                assert!(off <= time.error_ns, "{off} {}", time.error_ns);
                worst = worst.max(off);
                good += 1;
            }
        }
        let status = clock.gptp_status().unwrap();
        println!(
            "{asked_us} questions, at most {worst} ns off, {:?}",
            status.link
        );
        assert!(asked_us > 10);
        assert_eq!(status.link, Link::Capable);
        // We ask it as well, and it is answered.
        let asked = super::super::message::question(own, 77);
        send(&asked);
        let end = Instant::now() + Duration::from_secs(1);
        let mut got = Vec::new();
        while got.len() < 2 && Instant::now() < end {
            let mut bytes = [0; FRAME];
            let Some(received) = switch.receive(&mut bytes).unwrap() else {
                continue;
            };
            match Message::read(&bytes[..received.length]).map(|of| (of.sequence, of.body)) {
                Some((77, Body::Answer { arrived, to })) if to == own => got.push(arrived),
                Some((77, Body::AnswerFollowUp { left, to })) if to == own => got.push(left),
                _ => {}
            }
        }
        assert!(got.len() == 2 && got[0] <= got[1], "{got:?}");
        // The cable is out, and then in again.
        system("ip link set there down");
        let link = || clock.gptp_status().unwrap().link;
        let wait_for = |wanted: fn(Link) -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while !wanted(link()) {
                assert!(Instant::now() < end, "{:?}", link());
                thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for(|link| link != Link::Capable);
        system("ip link set there up");
        // Nobody answers any more in this test, but it asks again.
        wait_for(|link| link == Link::NoAnswer);
        system("ip link del here");
        wait_for(|link| link == Link::NoCard);
        let weak = Arc::downgrade(&clock.shared);
        drop(clock);
        thread::sleep(Duration::from_millis(2_500));
        assert_eq!(weak.strong_count(), 0, "the thread ends");
    }
}
