// SPDX-License-Identifier: Apache-2.0
//! The thread of a gPTP follower on a raw Ethernet socket.

use super::{
    super::{run::End, Clock, REACH_NS},
    follower::{Arrival, Follower, Settings, Status},
    message::{GROUP, PEER_BYTES, PROTOCOL},
};
use crate::io::RawTime;
use cassist_raw_ethernet::{Socket, Stamp};
use nix::{
    sys::eventfd::{EfdFlags, EventFd},
    time::{clock_gettime, ClockId},
};
use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

const ETHERNET: usize = 14;
/// More than any message of a clock, and more than a card makes of a short frame.
const FRAME: usize = 1_600;
/// The state is looked at so often, even if nothing arrives.
const TURN: Duration = Duration::from_millis(250);
/// While the time of a frame of ours is awaited, it is looked for so often.
const FETCH: Duration = Duration::from_millis(1);
/// Then it is given up, and the exchange is worth nothing.
const FETCH_MOST_NS: u64 = 50_000_000;
/// The time of a frame that is older than this is not believed: the time of day was set.
const OLDEST_NS: u64 = 1_000_000_000;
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

/// `socket` is one for the protocol of clocks, 0x88F7. Whoever opened it needed a right, and this
/// does not.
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
        awaited: None,
        wait: Duration::MAX,
    };
    let (shared, status) = (Arc::clone(&clock.shared), Shown::default());
    clock.gptp = Some(Arc::clone(&status));
    thread::Builder::new()
        .name("network-time".into())
        .spawn(move || {
            while end.read().is_err() {
                if runner.turn().is_err() {
                    // The network card can be gone for a while.
                    thread::sleep(RETRY);
                    let _ = runner.socket.join(GROUP);
                }
                let now = RawTime::now().ns();
                let (state, mapping) = runner.follower.state(now);
                shared.publish(state, mapping);
                *status.lock().unwrap_or_else(PoisonError::into_inner) = runner.follower.status();
            }
        })?;
    Ok(clock)
}

struct Runner {
    socket: Socket,
    follower: Follower,
    /// Since when the time of a frame of ours is awaited.
    awaited: Option<u64>,
    /// How long the socket waits, as it was told last.
    wait: Duration,
}

/// The local time of a time stamp of the kernel, which is in the time of day. That can be set at
/// any moment, so only the age counts, and only if it is a possible one.
fn local(stamp: Stamp) -> io::Result<Option<u64>> {
    if stamp.card {
        // The clock of the card. It is not followed yet.
        return Ok(None);
    }
    let day = |at: nix::sys::time::TimeSpec| Duration::from(at).as_nanos() as u64;
    let before = RawTime::now().ns();
    let now = day(clock_gettime(ClockId::CLOCK_REALTIME)?);
    let after = RawTime::now().ns();
    let middle = before + (after - before) / 2;
    let age = now.checked_sub(stamp.ns).filter(|age| *age < OLDEST_NS);
    Ok(age.map(|age| middle - age))
}

impl Runner {
    fn send(&mut self, message: &[u8; PEER_BYTES]) -> io::Result<()> {
        // Up to the least length of a frame.
        let mut frame = [0; ETHERNET + PEER_BYTES];
        frame[..6].copy_from_slice(&GROUP);
        frame[6..12].copy_from_slice(&self.socket.mac());
        frame[12..14].copy_from_slice(&PROTOCOL.to_be_bytes());
        frame[ETHERNET..].copy_from_slice(message);
        match self.socket.send(&frame) {
            // It is as if it had been lost on the way.
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            result => result?,
        }
        self.awaited = Some(RawTime::now().ns());
        self.fetch()
    }

    /// Takes the times of all of our frames that are known by now. What waits there takes its room
    /// from the frames that are received.
    fn fetch(&mut self) -> io::Result<()> {
        let mut frame = [0; FRAME];
        while let Some((length, stamp)) = self.socket.sent(&mut frame)? {
            self.awaited = None;
            let (Some(bytes), Some(at)) = (frame.get(ETHERNET..length), local(stamp)?) else {
                continue;
            };
            if let Some(after) = self.follower.sent(bytes, at) {
                self.send(&after)?;
            }
        }
        Ok(())
    }

    /// Waits for one message, and does what it asks for.
    fn turn(&mut self) -> io::Result<()> {
        let now = RawTime::now().ns();
        if let Some(question) = self.follower.ask(now) {
            self.send(&question)?;
        }
        self.awaited = self.awaited.filter(|since| now - since < FETCH_MOST_NS);
        let until = Duration::from_nanos(self.follower.ask_at().saturating_sub(now));
        let wait = match self.awaited {
            Some(_) => FETCH,
            None => until.clamp(FETCH, TURN),
        };
        if wait != self.wait {
            self.socket.set_timeout(wait)?;
            self.wait = wait;
        }
        let mut bytes = [0; FRAME];
        let received = self.socket.receive(&mut bytes)?;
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
            if let Some(answer) = self.follower.receive(&bytes[..length], arrival, now) {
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

    fn system(words: &str) {
        let mut words = words.split(' ');
        let mut command = std::process::Command::new(words.next().unwrap());
        assert!(command.args(words).status().unwrap().success());
    }

    /// A made-up switch on the other end of a virtual cable. Its clock is that of this computer
    /// plus a constant, and its times are those of the kernel, as ours.
    #[test]
    #[ignore = "needs a private network"]
    fn private_network_follows_a_neighbour_over_a_real_socket() {
        const AHEAD: u64 = 1_800_000_000_000_000_000;
        let mut cards = std::process::Command::new("ip");
        let cards = cards.args(["-o", "link", "show", "up"]).output().unwrap();
        assert!(cards.status.success() && cards.stdout.is_empty());
        system("ip link add here type veth peer name there");
        system("ip link set here up");
        system("ip link set there up");
        let settings = GptpSettings {
            max_error_ns: 1_000_000,
            most_delay_ns: 1_000_000,
        };
        let clock = Clock::follow_gptp(Socket::open("here", PROTOCOL).unwrap(), settings).unwrap();
        let switch = Socket::open("there", PROTOCOL).unwrap();
        switch.join(GROUP).unwrap();
        switch.set_stamps(false).unwrap();
        switch.set_timeout(Duration::from_millis(1)).unwrap();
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
        println!("{asked_us} questions, at most {worst} ns off, {status:?}");
        assert!(asked_us > 10);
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
        let weak = Arc::downgrade(&clock.shared);
        drop(clock);
        thread::sleep(Duration::from_millis(400));
        assert_eq!(weak.strong_count(), 0, "the thread ends");
    }
}
