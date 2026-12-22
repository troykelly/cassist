//! Local arrival-relative L16 playout. Not a shared clock, drift correction,
//! or physical presentation evidence. The owner supplies the monotonic clock
//! and the authorized, out-of-band group, peer, format and SSRC.

use super::{Error, Group, MulticastReceiver, Playout, Receive, Receiver, L16};
use std::{
    io,
    net::SocketAddr,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ingress {
    Datagram(Receive),
    /// Service the due playout interval before accepting further datagrams.
    Due,
    /// The old socket is closed; only the owner may explicitly rejoin.
    Detached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    AwaitingArrival,
    Early(Instant),
    /// One current interval only. `skipped` earlier intervals are gaps, not
    /// audio presented late. The caller must advance its local timeline by
    /// those intervals without replaying their samples.
    Due {
        skipped: u64,
        playout: Playout,
    },
}

/// The first accepted packet anchors local deadlines after fixed preroll.
/// Rejoin discards ingress mapping, never the local deadline schedule: the next
/// accepted packet waits for a full preroll on that same deadline grid.
pub struct Arrival {
    group: Group,
    peer: SocketAddr,
    ingress: Option<MulticastReceiver>,
    receiver: Receiver,
    timeline: Timeline,
}

struct Timeline {
    period_numerator: u128,
    rate: u128,
    preroll: u64,
    origin: Option<Instant>,
    next: u64,
    /// Silent intervals still due before a rejoined mapping starts playout.
    hold: u64,
    last: Option<Instant>,
}

fn timing_error() -> io::Error {
    io::Error::other("invalid arrival playout clock")
}

impl Timeline {
    fn new(format: L16, preroll: usize) -> Self {
        Self {
            period_numerator: format.0.frames as u128 * 1_000_000_000,
            rate: u128::from(format.0.rate),
            preroll: preroll as u64,
            origin: None,
            next: 0,
            hold: 0,
            last: None,
        }
    }

    fn observe(&mut self, now: Instant) -> io::Result<()> {
        if self.last.is_some_and(|last| now < last) {
            return Err(timing_error());
        }
        self.last = Some(now);
        Ok(())
    }

    fn offset(&self, interval: u64) -> io::Result<Duration> {
        // Ceiling rounds deadlines upwards. Derive each from the same origin
        // instead of accumulating per-packet rounding at e.g. 44.1 kHz.
        let ns = (u128::from(interval) * self.period_numerator).div_ceil(self.rate);
        Ok(Duration::from_nanos(
            u64::try_from(ns).map_err(|_| timing_error())?,
        ))
    }

    /// Place the first packet of a new ingress mapping. The first join sets the
    /// grid origin. A rejoin keeps the grid and rounds its preroll up to it.
    fn anchor(&mut self, now: Instant) -> io::Result<()> {
        let Some(deadline) = self.deadline()? else {
            self.origin = Some(
                now.checked_add(self.offset(self.preroll)?)
                    .ok_or_else(timing_error)?,
            );
            return Ok(());
        };
        let previous = match (self.origin, self.next.checked_sub(1)) {
            (Some(origin), Some(previous)) => origin.checked_add(self.offset(previous)?),
            _ => None,
        };
        let ahead = if previous == Some(now) {
            // Exactly on the grid. Compare the rounded deadline itself: at
            // 44.1 kHz two can be a fraction of 1 ns less than a period apart.
            1
        } else {
            let lead = deadline
                .checked_duration_since(now)
                .ok_or_else(timing_error)?;
            u64::try_from(lead.as_nanos() * self.rate / self.period_numerator)
                .map_err(|_| timing_error())?
        };
        self.hold = self.preroll.saturating_sub(ahead);
        Ok(())
    }

    fn deadline(&self) -> io::Result<Option<Instant>> {
        self.origin
            .map(|origin| {
                origin
                    .checked_add(self.offset(self.next)?)
                    .ok_or_else(timing_error)
            })
            .transpose()
    }

    fn advance(&mut self, now: Instant) -> io::Result<u64> {
        let origin = self.origin.ok_or_else(timing_error)?;
        let elapsed = now
            .checked_duration_since(origin)
            .ok_or_else(timing_error)?;
        let due = u64::try_from(elapsed.as_nanos() * self.rate / self.period_numerator)
            .map_err(|_| timing_error())?;
        let skipped = due.checked_sub(self.next).ok_or_else(timing_error)?;
        let next = due.checked_add(1).ok_or_else(timing_error)?;
        origin
            .checked_add(self.offset(next)?)
            .ok_or_else(timing_error)?;
        self.next = next;
        Ok(skipped)
    }
}

impl Arrival {
    /// Caller prequalifies the exact route independently. SSRC and peer are
    /// filters only; ordinary L16 multicast is not authenticated or encrypted.
    ///
    /// `window` must be at least `preroll + 2`. Rounding a rejoin up to the
    /// local grid can add almost one interval to preroll. The remaining
    /// `window - preroll - 1` intervals bound how much later than its successors
    /// the first packet may arrive. With no such margin, a slightly late first
    /// packet puts every later one outside the window until another rejoin.
    pub fn join(
        group: Group,
        peer: SocketAddr,
        format: L16,
        window: usize,
        preroll: usize,
        ssrc: u32,
    ) -> io::Result<Self> {
        if preroll == 0 || preroll > window.saturating_sub(2) {
            return Err(super::invalid("invalid arrival playout preroll"));
        }
        let receiver = Receiver::new(format, window, Some(ssrc))
            .map_err(|_| super::invalid("invalid arrival playout window"))?;
        let timeline = Timeline::new(format, preroll);
        if timeline.period_numerator < timeline.rate {
            return Err(super::invalid(
                "arrival interval is shorter than one nanosecond",
            ));
        }
        let ingress = group.join(peer)?;
        Ok(Self {
            group,
            peer,
            ingress: Some(ingress),
            receiver,
            timeline,
        })
    }

    /// Deadline, if anchored. Use an external bounded wait, never an internal
    /// retry loop. `now` in receive/pull must come from the same local clock.
    pub fn deadline(&self) -> io::Result<Option<Instant>> {
        self.timeline.deadline()
    }

    /// Poll at most one datagram, after sampling the local monotonic clock.
    /// Acceptance time is a user-space observation, not a kernel timestamp.
    pub fn receive(&mut self, now: Instant) -> io::Result<Ingress> {
        self.poll(now, |ingress, receiver| {
            ingress.map(|ingress| ingress.receive(receiver)).transpose()
        })
    }

    fn poll(
        &mut self,
        now: Instant,
        receive: impl FnOnce(
            Option<&mut MulticastReceiver>,
            &mut Receiver,
        ) -> io::Result<Option<Receive>>,
    ) -> io::Result<Ingress> {
        self.timeline.observe(now)?;
        if self.deadline()?.is_some_and(|deadline| now >= deadline) {
            return Ok(Ingress::Due);
        }
        let mapped = self.receiver.cursor.map(|cursor| cursor.sequence);
        let Some(received) = receive(self.ingress.as_mut(), &mut self.receiver)? else {
            return Ok(Ingress::Detached);
        };
        if received == Receive::Accepted {
            match (mapped, &self.receiver.cursor) {
                (Some(before), Some(cursor)) => {
                    // An earlier packet moved the tentative start back. Spend
                    // held silence on it, so later packets keep their deadline
                    // and the reorder window is not consumed by extra delay.
                    let moved = before.wrapping_sub(cursor.sequence);
                    self.timeline.hold = self.timeline.hold.saturating_sub(u64::from(moved));
                }
                _ => self.timeline.anchor(now)?,
            }
        }
        Ok(Ingress::Datagram(received))
    }

    /// Pull at most one current interval, without burst catch-up. Large stalls
    /// close the old ingress and clear all slots: a queued datagram after wrap
    /// must not resurrect an earlier mapping. Owner must explicitly rejoin.
    /// This does not authenticate new arrivals or prevent peer replay.
    pub fn pull(&mut self, now: Instant, pcm: &mut [f32]) -> io::Result<Pull> {
        if pcm.len() != self.receiver.format.samples_per_packet() {
            return Err(super::invalid("invalid arrival PCM block"));
        }
        self.timeline.observe(now)?;
        let Some(deadline) = self.deadline()? else {
            return Ok(Pull::AwaitingArrival);
        };
        if now < deadline {
            return Ok(Pull::Early(deadline));
        }
        let skipped = self.timeline.advance(now)?;
        if skipped >= self.receiver.slots.len() as u64 {
            self.detach();
        } else if skipped != 0 {
            let held = self.timeline.hold.min(skipped);
            self.timeline.hold -= held;
            if skipped != held {
                self.receiver.discard((skipped - held) as usize);
            }
        }
        if self.timeline.hold != 0 {
            // Leave the receiver unpulled: its start stays open to reordering.
            self.timeline.hold -= 1;
            pcm.fill(0.0);
            return Ok(Pull::Due {
                skipped,
                playout: Playout::Silence,
            });
        }
        let playout = self.receiver.pull(pcm).map_err(|err| match err {
            Error::Block => super::invalid("invalid arrival PCM block"),
            _ => io::Error::other("invalid arrival receiver state"),
        })?;
        Ok(Pull::Due { skipped, playout })
    }

    /// Drop the actual socket and all queued data without resetting time.
    pub fn detach(&mut self) {
        self.ingress = None;
        self.timeline.hold = 0;
        self.receiver.rejoin();
    }

    /// Explicit owner action; never triggered by a stray or reordered packet.
    /// A failed join leaves the ingress detached while deadlines continue. The
    /// next accepted packet plays at the first deadline at least one preroll
    /// away. Due pulls before it return silence.
    pub fn rejoin(&mut self) -> io::Result<()> {
        self.detach();
        self.ingress = Some(self.group.join(self.peer)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtp::{Interface, Packetizer, RtpStart};
    use std::net::Ipv4Addr;

    fn packetizer(format: L16) -> Packetizer {
        Packetizer::new(
            format,
            0,
            RtpStart {
                ssrc: 7,
                sequence: u16::MAX,
                timestamp: u32::MAX - 23,
            },
        )
    }

    fn group(port: u16) -> Group {
        Group::new(
            (Ipv4Addr::new(239, 255, 255, 98), port).into(),
            Interface::V4(Ipv4Addr::LOCALHOST),
        )
        .unwrap()
    }

    fn socketless(format: L16) -> Arrival {
        sized(format, 4, 1)
    }

    fn sized(format: L16, window: usize, preroll: usize) -> Arrival {
        assert!(preroll + 2 <= window, "sizes refused by join");
        Arrival {
            group: group(9),
            peer: (Ipv4Addr::LOCALHOST, 10).into(),
            ingress: None,
            receiver: Receiver::new(format, window, Some(7)).unwrap(),
            timeline: Timeline::new(format, preroll),
        }
    }

    fn feed(arrival: &mut Arrival, now: Instant, bytes: &[u8]) -> Ingress {
        arrival
            .poll(now, |_, receiver| {
                Ok(Some(match receiver.insert(bytes) {
                    Ok(()) => Receive::Accepted,
                    Err(err) => Receive::Dropped(err),
                }))
            })
            .unwrap()
    }

    const INTERVAL: Duration = Duration::from_millis(1);

    fn millisecond() -> L16 {
        L16::new(98, 48_000, 1, 48).unwrap()
    }

    fn level(index: usize) -> f32 {
        (index + 1) as f32 / 128.0
    }

    /// Packets with distinct levels. Sequence and timestamp both wrap between
    /// the first two, and restart in every call like a new sender epoch.
    fn wire(count: usize) -> Vec<Vec<u8>> {
        let mut tx = packetizer(millisecond());
        let mut packets = Vec::new();
        for index in 0..count {
            let start = index as u64 * 48;
            tx.push(start..start + 48, &[level(index); 48], |bytes| {
                packets.push(bytes.to_vec())
            })
            .unwrap();
        }
        packets
    }

    fn accept(arrival: &mut Arrival, now: Instant, bytes: &[u8]) {
        assert_eq!(
            feed(arrival, now, bytes),
            Ingress::Datagram(Receive::Accepted)
        );
    }

    /// Pull at `now`, returning skipped intervals and the level (0 if silent).
    fn due(arrival: &mut Arrival, now: Instant) -> (u64, f32) {
        let mut pcm = [f32::NAN; 48];
        let Pull::Due { skipped, playout } = arrival.pull(now, &mut pcm).unwrap() else {
            panic!("pull was not due");
        };
        assert_eq!(playout == Playout::Silence, pcm[0] == 0.0);
        assert_eq!(pcm, [pcm[0]; 48]);
        (skipped, pcm[0])
    }

    /// Service consecutive deadlines punctually, delivering time-ordered
    /// packets between them. Every packet must be accepted.
    fn play(arrival: &mut Arrival, packets: &[(Instant, &[u8])], pulls: usize) -> Vec<f32> {
        let mut packets = packets.iter().peekable();
        let played = (0..pulls)
            .map(|_| {
                let deadline = arrival.deadline().unwrap().unwrap();
                while let Some((at, bytes)) = packets.next_if(|(at, _)| *at < deadline) {
                    accept(arrival, *at, bytes);
                }
                let (skipped, level) = due(arrival, deadline);
                assert_eq!(skipped, 0);
                assert_eq!(arrival.deadline().unwrap(), Some(deadline + INTERVAL));
                level
            })
            .collect();
        assert!(packets.next().is_none(), "undelivered packets");
        played
    }

    /// Miss 99 deadlines, so that the pull detaches. Returns the last serviced
    /// deadline; the next is one interval later.
    fn stall(arrival: &mut Arrival) -> Instant {
        let late = arrival.deadline().unwrap().unwrap() + 99 * INTERVAL;
        assert_eq!(due(arrival, late), (99, 0.0));
        assert_eq!(arrival.receive(late).unwrap(), Ingress::Detached);
        assert_eq!(arrival.deadline().unwrap(), Some(late + INTERVAL));
        late
    }

    fn stalled(window: usize, preroll: usize) -> (Arrival, Instant) {
        let mut arrival = sized(millisecond(), window, preroll);
        accept(&mut arrival, Instant::now(), &wire(1)[0]);
        assert_eq!(play(&mut arrival, &[], 1), [level(0)]);
        let grid = stall(&mut arrival);
        (arrival, grid)
    }

    #[test]
    fn rejoin_rebuilds_depth_and_absorbs_jitter() {
        let (mut arrival, grid) = stalled(4, 2);
        // Accepted 10 us before a deadline: without preroll, a next packet
        // 50 us late misses its interval.
        let first = grid + Duration::from_micros(990);
        let packets = wire(8);
        let mut arrivals: Vec<_> = [0, 50, 900, 20, 1_990, 0, 50, 700]
            .into_iter()
            .zip(&packets)
            .enumerate()
            .map(|(index, (late, bytes))| {
                let at = first + index as u32 * INTERVAL + Duration::from_micros(late);
                (at, bytes.as_slice())
            })
            .collect();
        arrivals.sort_by_key(|(at, _)| *at);
        let mut expected = vec![0.0; 2];
        expected.extend((0..8).map(level));
        assert_eq!(play(&mut arrival, &arrivals, 10), expected);
    }

    #[test]
    fn smallest_window_holds_exact_silence_and_survives_a_late_first_packet() {
        for preroll in [1, 2, 3, 62] {
            for late in [0, 1] {
                // A packet accepted exactly on the grid needs no rounding up.
                for (phase, silent) in [(0, preroll - 1), (1, preroll), (5, preroll)] {
                    let (mut arrival, grid) = stalled(preroll + 2, preroll);
                    let first = grid + Duration::from_micros(phase);
                    let packets = wire(20);
                    // Later packets are `late` intervals early for the first.
                    let arrivals: Vec<_> = packets
                        .iter()
                        .enumerate()
                        .map(|(index, bytes)| {
                            let at = first + index.saturating_sub(late) as u32 * INTERVAL;
                            (at, bytes.as_slice())
                        })
                        .collect();
                    let mut expected = vec![0.0; silent];
                    expected.extend((0..20).map(level));
                    assert_eq!(
                        play(&mut arrival, &arrivals, silent + 20),
                        expected,
                        "preroll {preroll}, late {late}, phase {phase} us"
                    );
                }
            }
        }
    }

    #[test]
    fn join_refuses_windows_without_rejoin_margin_before_opening_a_socket() {
        let peer = (Ipv4Addr::LOCALHOST, 10).into();
        for (window, preroll) in [
            (0, 1),
            (1, 1),
            (2, 0),
            (2, 1),
            (4, 3),
            (4, 4),
            (64, 63),
            (64, usize::MAX),
            (usize::MAX, usize::MAX),
        ] {
            let refused = Arrival::join(group(9), peer, millisecond(), window, preroll, 7);
            assert_eq!(
                refused.err().map(|error| error.to_string()).as_deref(),
                Some("invalid arrival playout preroll"),
                "window {window}, preroll {preroll}"
            );
        }
    }

    #[test]
    fn rejoin_on_a_rounded_deadline_adds_no_interval() {
        let sample = Instant::now();
        let mut timeline = Timeline::new(L16::new(10, 44_100, 2, 1).unwrap(), 2);
        timeline.anchor(sample).unwrap();
        for _ in 0..441 {
            let deadline = timeline.deadline().unwrap().unwrap();
            assert_eq!(timeline.advance(deadline).unwrap(), 0);
            timeline.anchor(deadline).unwrap();
            assert_eq!(timeline.hold, 1);
            timeline.anchor(deadline + Duration::from_nanos(1)).unwrap();
            assert_eq!(timeline.hold, 2);
        }
    }

    #[test]
    fn repeated_stalls_each_rebuild_preroll_and_count_skips() {
        let (mut arrival, mut grid) = stalled(5, 3);
        let packets = wire(2);
        for _ in 0..3 {
            let first = grid + INTERVAL / 2;
            for bytes in &packets {
                accept(&mut arrival, first, bytes);
            }
            // Late by one: two of the three held intervals elapse.
            assert_eq!(due(&mut arrival, grid + 2 * INTERVAL), (1, 0.0));
            assert_eq!(play(&mut arrival, &[], 3), [0.0, level(0), level(1)]);

            // Late across the end of the hold: only the first packet is lost.
            grid = stall(&mut arrival);
            for bytes in &packets {
                accept(&mut arrival, grid + INTERVAL / 2, bytes);
            }
            assert_eq!(play(&mut arrival, &[], 1), [0.0]);
            assert_eq!(due(&mut arrival, grid + 5 * INTERVAL), (3, level(1)));

            // Stalling again during the hold leaves none of it behind.
            grid = stall(&mut arrival);
            accept(&mut arrival, grid + INTERVAL / 2, &packets[0]);
            grid = stall(&mut arrival);
            assert_eq!(arrival.timeline.hold, 0);
        }
    }

    #[test]
    fn rejoin_reorder_keeps_the_first_accepted_packets_deadline() {
        let (mut arrival, grid) = stalled(4, 2);
        let first = grid + INTERVAL / 2;
        let packets = wire(5);
        let mut foreign = packets[0].clone();
        foreign[11] ^= 1;
        for (index, bytes, expected) in [
            (0, &foreign, Receive::Dropped(Error::ForeignSource)),
            (1, &packets[1], Receive::Accepted),
            (2, &packets[1], Receive::Dropped(Error::Duplicate)),
            (3, &packets[0], Receive::Accepted),
            (4, &packets[0], Receive::Dropped(Error::Duplicate)),
            (5, &packets[4], Receive::Dropped(Error::ResyncRequired)),
        ] {
            assert_eq!(
                feed(&mut arrival, first, bytes),
                Ingress::Datagram(expected),
                "arrival {index}"
            );
        }
        let arrivals = [
            (first + INTERVAL, packets[2].as_slice()),
            (first + 2 * INTERVAL, packets[3].as_slice()),
            (first + 3 * INTERVAL, packets[4].as_slice()),
        ];
        assert_eq!(
            play(&mut arrival, &arrivals, 6),
            [0.0, level(0), level(1), level(2), level(3), level(4)]
        );
    }

    #[test]
    fn first_join_keeps_its_exact_preroll_without_held_silence() {
        let sample = Instant::now();
        let packets = wire(4);
        let mut arrival = sized(millisecond(), 4, 2);
        accept(&mut arrival, sample, &packets[1]);
        assert_eq!(arrival.deadline().unwrap(), Some(sample + 2 * INTERVAL));
        accept(&mut arrival, sample, &packets[0]);
        assert_eq!(arrival.deadline().unwrap(), Some(sample + 2 * INTERVAL));
        let arrivals = [
            (sample + INTERVAL, packets[2].as_slice()),
            (sample + 2 * INTERVAL, packets[3].as_slice()),
        ];
        assert_eq!(
            play(&mut arrival, &arrivals, 4),
            [level(0), level(1), level(2), level(3)]
        );
    }

    #[test]
    fn rejected_packets_cannot_start_or_shift_the_arrival_clock() {
        let sample = Instant::now();
        let interval = Duration::from_millis(1);
        let format = L16::new(98, 48_000, 1, 48).unwrap();
        let mut arrival = socketless(format);
        let mut tx = packetizer(format);
        tx.push(0..48, &[0.25; 48], |bytes| {
            let mut invalid = bytes.to_vec();
            for (index, xor, error) in [
                (0, 128, Error::Datagram),
                (1, 1, Error::Payload),
                (11, 1, Error::ForeignSource),
            ] {
                invalid[index] ^= xor;
                assert_eq!(
                    feed(&mut arrival, sample, &invalid),
                    Ingress::Datagram(Receive::Dropped(error))
                );
                assert_eq!(arrival.deadline().unwrap(), None);
                invalid[index] ^= xor;
            }
            assert_eq!(
                feed(&mut arrival, sample + interval, bytes),
                Ingress::Datagram(Receive::Accepted)
            );
        })
        .unwrap();
        let due = sample + 2 * interval;
        assert_eq!(arrival.deadline().unwrap(), Some(due));
        arrival.detach();
        tx.push(48..96, &[0.75; 48], |bytes| {
            assert_eq!(
                feed(&mut arrival, sample + interval, bytes),
                Ingress::Datagram(Receive::Accepted)
            );
        })
        .unwrap();
        assert_eq!(arrival.deadline().unwrap(), Some(due));
        let mut pcm = [0.0; 48];
        assert_eq!(
            arrival.pull(due, &mut pcm).unwrap(),
            Pull::Due {
                skipped: 0,
                playout: Playout::Audio
            }
        );
        assert_eq!(pcm, [0.75; 48]);
    }

    #[test]
    fn fractional_deadlines_do_not_accumulate_rounding() {
        let sample = Instant::now();
        let format = L16::new(10, 44_100, 2, 1).unwrap();
        let mut timeline = Timeline::new(format, 1);
        timeline.observe(sample).unwrap();
        timeline.anchor(sample).unwrap();
        let start = sample + Duration::from_nanos(22_676);
        assert_eq!(timeline.deadline().unwrap(), Some(start));
        assert_eq!(timeline.advance(start).unwrap(), 0);
        assert_eq!(
            timeline.deadline().unwrap(),
            Some(start + Duration::from_nanos(22_676))
        );
        let late = start + Duration::from_secs(1);
        timeline.observe(late).unwrap();
        assert_eq!(timeline.advance(late).unwrap(), 44_099);
        assert_eq!(
            timeline.deadline().unwrap(),
            Some(late + Duration::from_nanos(22_676))
        );
        assert!(timeline.observe(sample).is_err());
    }

    #[test]
    fn late_pull_skips_old_pcm_and_detaches_at_window_bound() {
        let sample = Instant::now();
        let interval = Duration::from_millis(1);
        let format = L16::new(98, 48_000, 1, 48).unwrap();
        let mut arrival = socketless(format);
        let mut pcm = [0.0; 48];
        assert_eq!(
            arrival.pull(sample, &mut pcm).unwrap(),
            Pull::AwaitingArrival
        );
        let mut tx = packetizer(format);
        for (position, value) in [(0, 0.25), (48, 0.5), (96, 0.75)] {
            tx.push(position..position + 48, &[value; 48], |bytes| {
                assert_eq!(
                    feed(&mut arrival, sample, bytes),
                    Ingress::Datagram(Receive::Accepted)
                );
            })
            .unwrap();
        }
        let start = sample + interval;
        assert_eq!(arrival.pull(sample, &mut pcm).unwrap(), Pull::Early(start));
        assert_eq!(arrival.receive(start + interval).unwrap(), Ingress::Due);
        assert_eq!(
            arrival.pull(start + interval, &mut pcm).unwrap(),
            Pull::Due {
                skipped: 1,
                playout: Playout::Audio
            }
        );
        assert_eq!(pcm, [0.5; 48]);
        assert_eq!(
            arrival.pull(start + interval, &mut pcm).unwrap(),
            Pull::Early(start + 2 * interval)
        );
        let late = start + 4_000_002 * interval;
        assert_eq!(
            arrival.pull(late, &mut pcm).unwrap(),
            Pull::Due {
                skipped: 4_000_000,
                playout: Playout::Silence
            }
        );
        assert_eq!(pcm, [0.0; 48]);
        assert_eq!(arrival.receive(late).unwrap(), Ingress::Detached);
        assert_eq!(arrival.deadline().unwrap(), Some(late + interval));
        assert!(arrival.receiver.cursor.is_none());
        assert!(arrival.receiver.slots.iter().all(|slot| !slot.present));
    }

    // Don't run on a host/shared namespace. Network-namespace provisioning is
    // deliberately outside this fixture. The runner supplies the net:[inode]
    // identity of its *parent* namespace, before entering a private one.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a verified isolated, loopback-only Linux network namespace"]
    fn joined_ipv4_loopback_arrival() {
        use std::{fs, net::UdpSocket, thread};

        let parent = std::env::var("CASSIST_SYNTHETIC_PARENT_NETNS").unwrap();
        let ino = parent
            .strip_prefix("net:[")
            .and_then(|p| p.strip_suffix(']'))
            .unwrap();
        assert!(ino.parse::<u64>().is_ok_and(|value| value != 0));
        let own = fs::read_link("/proc/self/ns/net").unwrap();
        assert_ne!(own.to_str().unwrap(), parent);
        assert_ne!(own, fs::read_link("/proc/1/ns/net").unwrap());
        let interfaces = fs::read_to_string("/proc/net/dev").unwrap();
        let names: Vec<_> = interfaces
            .lines()
            .skip(2)
            .map(|line| line.split_once(':').unwrap().0.trim())
            .collect();
        assert_eq!(names, ["lo"]);

        let destination = Ipv4Addr::new(239, 255, 255, 98);
        let reservation = UdpSocket::bind((destination, 0)).unwrap();
        let group = group(reservation.local_addr().unwrap().port());
        drop(reservation);
        let tx = group
            .sender((Ipv4Addr::LOCALHOST, 0).into(), 0, true)
            .unwrap();
        let foreign = group
            .sender((Ipv4Addr::LOCALHOST, 0).into(), 0, true)
            .unwrap();
        let format = L16::new(98, 48_000, 1, 48).unwrap();
        let mut arrival = Arrival::join(group, tx.local_addr().unwrap(), format, 4, 2, 7).unwrap();
        let mut packetizer = packetizer(format);
        let mut pcm = [0.0; 48];
        let now = Instant::now();
        assert_eq!(
            arrival.receive(now).unwrap(),
            Ingress::Datagram(Receive::Idle)
        );
        let poll = |arrival: &mut Arrival, clock: &dyn Fn() -> Instant| {
            let until = Instant::now() + Duration::from_secs(1);
            loop {
                assert!(
                    Instant::now() < until,
                    "isolated multicast receive timed out"
                );
                let sample = clock();
                match arrival.receive(sample).unwrap() {
                    Ingress::Datagram(Receive::Idle) => thread::sleep(Duration::from_millis(1)),
                    event => break (sample, event),
                }
            }
        };
        packetizer
            .push(0..48, &[0.25; 48], |bytes| {
                foreign.send(bytes).unwrap();
                assert_eq!(
                    poll(&mut arrival, &Instant::now).1,
                    Ingress::Datagram(Receive::Dropped(Error::ForeignSource))
                );
                assert_eq!(arrival.deadline().unwrap(), None);
                tx.send(bytes).unwrap();
            })
            .unwrap();
        let (accepted, event) = poll(&mut arrival, &Instant::now);
        assert_eq!(event, Ingress::Datagram(Receive::Accepted));
        let first = accepted + Duration::from_millis(2);
        // Use real acceptance and explicit clock samples for pull, not a wall
        // sleep pretending to demonstrate scheduling or audible playback.
        assert_eq!(
            arrival.pull(accepted, &mut pcm).unwrap(),
            Pull::Early(first)
        );
        assert_eq!(
            arrival.pull(first, &mut pcm).unwrap(),
            Pull::Due {
                skipped: 0,
                playout: Playout::Audio
            }
        );
        assert_eq!(pcm, [0.25; 48]);
        packetizer
            .push(48..96, &[0.5; 48], |bytes| tx.send(bytes).unwrap())
            .unwrap();
        arrival.rejoin().unwrap();
        assert_eq!(
            arrival.receive(first).unwrap(),
            Ingress::Datagram(Receive::Idle)
        );
        let next = first + Duration::from_millis(1);
        assert_eq!(
            arrival.pull(next, &mut pcm).unwrap(),
            Pull::Due {
                skipped: 0,
                playout: Playout::Silence
            }
        );
        assert_eq!(pcm, [0.0; 48]);
        let next_deadline = arrival.deadline().unwrap().unwrap();
        packetizer
            .push(96..144, &[0.75; 48], |bytes| tx.send(bytes).unwrap())
            .unwrap();
        assert_eq!(
            poll(&mut arrival, &|| next).1,
            Ingress::Datagram(Receive::Accepted)
        );
        // Accepted exactly one interval before the next deadline, so preroll 2
        // needs one held interval on the unchanged grid before audio.
        assert_eq!(arrival.deadline().unwrap(), Some(next_deadline));
        assert_eq!(
            arrival.pull(next_deadline, &mut pcm).unwrap(),
            Pull::Due {
                skipped: 0,
                playout: Playout::Silence
            }
        );
        assert_eq!(pcm, [0.0; 48]);
        let audible = next_deadline + Duration::from_millis(1);
        assert_eq!(arrival.deadline().unwrap(), Some(audible));
        assert_eq!(
            arrival.pull(audible, &mut pcm).unwrap(),
            Pull::Due {
                skipped: 0,
                playout: Playout::Audio
            }
        );
        assert_eq!(pcm, [0.75; 48]);
    }
}
