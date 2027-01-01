//! Clocks are made up here, so every true offset is known. Sockets are used only
//! on loopback, with the same made-up clocks. Nothing here measures a network, a
//! real clock or sound.
use cassist_engine::shared_time::{
    Answered, Due, Error, Estimator, Exchange, Follower, Heard, Responder, Timeline, Wanted,
    MESSAGE_BYTES, SAMPLE_RATE,
};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    thread,
    time::{Duration, Instant},
};

const US: u64 = 1_000;
const MS: u64 = 1_000 * US;
const SECOND: u64 = 1_000 * MS;

/// SplitMix64, so that every run is the same.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}

/// A clock with a wrong speed that may change.
struct Clock {
    /// In units of a billionth of a nanosecond.
    value: u128,
    ppb: i64,
}

impl Clock {
    fn new(start: u64) -> Self {
        Self {
            value: u128::from(start) * 1_000_000_000,
            ppb: 0,
        }
    }

    fn pass(&mut self, ns: u64) {
        let speed = 1_000_000_000_u64.checked_add_signed(self.ppb).unwrap();
        self.value += u128::from(ns) * u128::from(speed);
    }

    fn now(&self) -> u64 {
        u64::try_from(self.value / 1_000_000_000).unwrap()
    }
}

struct World {
    local: Clock,
    remote: Clock,
}

impl World {
    fn pass(&mut self, ns: u64) {
        self.local.pass(ns);
        self.remote.pass(ns);
    }

    fn exchange(&mut self, out: u64, held: u64, back: u64) -> Exchange {
        let asked = self.local.now();
        self.pass(out);
        let received = self.remote.now();
        self.pass(held);
        let answered = self.remote.now();
        self.pass(back);
        Exchange {
            asked,
            received,
            answered,
            heard: self.local.now(),
        }
    }

    /// Checks the limits now, and returns the stated error.
    fn check(&self, estimator: &Estimator) -> u64 {
        let now = self.local.now();
        let truth = self.remote.now() as i64 - now as i64;
        let offset = estimator.offset(now).unwrap();
        assert!(
            offset.ns.abs_diff(truth) <= offset.error_ns,
            "{offset:?} does not hold {truth}"
        );
        offset.error_ns
    }
}

#[test]
fn the_true_offset_never_leaves_the_stated_limits() {
    // How far each clock may be from true speed. Together they stay below the
    // limit of 500 ppm, with room for whole nanoseconds.
    for wander in [0, 50_000, 240_000] {
        for (local, remote) in [(0, 0), (90_000 * SECOND, 7), (3, 90_000 * SECOND)] {
            let mut random = Random(wander ^ local ^ remote.rotate_left(7));
            let mut world = World {
                local: Clock::new(local),
                remote: Clock::new(remote),
            };
            let mut estimator = Estimator::default();
            let mut worst = 0;
            for round in 0..4_000 {
                for clock in [&mut world.local, &mut world.remote] {
                    clock.ppb = random.below(2 * wander + 1) as i64 - wander as i64;
                }
                // Half of all ways are slow, and never both ways alike.
                let mut way = || match random.below(2) {
                    0 => 100 * US + random.below(300 * US),
                    _ => MS + random.below(30 * MS),
                };
                let (out, back) = (way(), way());
                let held = random.below(200 * US);
                let exchange = world.exchange(out, held, back);
                if random.below(10) >= 3 {
                    assert_eq!(estimator.submit(exchange), Ok(false), "round {round}");
                }
                if estimator.offset(world.local.now()).is_some() {
                    world.check(&estimator);
                    world.pass(random.below(250 * MS) + MS);
                    let error = world.check(&estimator);
                    if round > 100 {
                        worst = worst.max(error);
                    }
                }
            }
            // The limits must also be worth something despite slow answers.
            assert!(worst < 5 * MS, "{worst} ns with {wander} ppb");
        }
    }
}

#[test]
fn an_old_limit_still_holds_at_the_greatest_difference_in_speed() {
    for ppb in [500_000, -500_000] {
        let mut world = World {
            local: Clock::new(5 * SECOND),
            remote: Clock::new(9 * SECOND),
        };
        world.remote.ppb = ppb;
        let mut estimator = Estimator::default();
        let exchange = world.exchange(0, 0, 0);
        assert_eq!(estimator.submit(exchange), Ok(false));
        for second in 1..=1_000 {
            world.pass(SECOND);
            // The truth lies at the very edge, so a wider limit would show too.
            let error = world.check(&estimator);
            assert!((500 * US * second..=500 * US * second + 2).contains(&error));
        }
    }
}

#[test]
fn one_slow_way_does_not_shift_the_estimate_beyond_its_error() {
    // Halving the round trip would be wrong by 10 ms here, and not say so.
    let mut estimator = Estimator::default();
    let mut submit = |asked, received, answered, heard| {
        estimator
            .submit(Exchange {
                asked,
                received,
                answered,
                heard,
            })
            .unwrap();
        estimator.offset(heard).unwrap()
    };
    let first = submit(0, 20 * MS, 20 * MS, 20 * MS);
    assert!(first.ns.unsigned_abs() <= first.error_ns);
    assert!((10 * MS..10 * MS + 20 * US).contains(&first.error_ns));
    // Slow the other way. Each exchange supplies the limit it knows well.
    let second = submit(21 * MS, 21 * MS, 21 * MS, 41 * MS);
    assert!(second.ns.unsigned_abs() <= second.error_ns);
    assert!(second.error_ns < 20 * US, "{second:?}");
}

#[test]
fn a_sleeping_computer_starts_the_estimate_again() {
    for local_sleeps in [true, false] {
        let mut world = World {
            local: Clock::new(5 * SECOND),
            remote: Clock::new(9 * SECOND),
        };
        let mut estimator = Estimator::default();
        for _ in 0..10 {
            let exchange = world.exchange(200 * US, 0, 200 * US);
            assert_eq!(estimator.submit(exchange), Ok(false));
            world.pass(100 * MS);
        }
        // The clock of the one asleep stands still.
        let awake = if local_sleeps {
            &mut world.remote
        } else {
            &mut world.local
        };
        awake.pass(SECOND);
        let exchange = world.exchange(200 * US, 0, 200 * US);
        assert_eq!(estimator.submit(exchange), Ok(true));
        assert!(world.check(&estimator) < 250 * US);
    }
}

#[test]
fn impossible_and_late_exchanges_change_nothing() {
    let good = Exchange {
        asked: SECOND,
        received: 5 * SECOND,
        answered: 5 * SECOND + US,
        heard: SECOND + 100 * US,
    };
    let mut estimator = Estimator::default();
    assert_eq!(estimator.offset(SECOND), None);
    assert_eq!(estimator.submit(good), Ok(false));
    let known = estimator.offset(2 * SECOND);
    assert!(known.is_some());
    let cases = [
        // Heard before it was asked, answered before it was received.
        (
            Exchange {
                heard: SECOND - 1,
                ..good
            },
            Error::Impossible,
        ),
        (
            Exchange {
                answered: 5 * SECOND - 1,
                ..good
            },
            Error::Impossible,
        ),
        // Held for longer than the whole exchange took.
        (
            Exchange {
                answered: 5 * SECOND + MS,
                ..good
            },
            Error::Impossible,
        ),
        (
            Exchange {
                heard: u64::MAX,
                ..good
            },
            Error::Impossible,
        ),
        (
            Exchange {
                received: u64::MAX,
                answered: u64::MAX,
                ..good
            },
            Error::Impossible,
        ),
        (
            Exchange {
                asked: SECOND - MS,
                heard: SECOND,
                ..good
            },
            Error::Order,
        ),
    ];
    for (exchange, error) in cases {
        assert_eq!(estimator.submit(exchange), Err(error), "{exchange:?}");
        assert_eq!(estimator.offset(2 * SECOND), known);
    }
    // Nothing is known about a time before the latest answer.
    assert_eq!(estimator.offset(good.heard - 1), None);
}

fn loopback() -> SocketAddr {
    (Ipv4Addr::LOCALHOST, 0).into()
}

/// Repeats `poll` until something arrived.
fn arrive<T: PartialEq>(nothing: T, mut poll: impl FnMut() -> T) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let result = poll();
        if result != nothing {
            return result;
        }
        assert!(Instant::now() < end, "nothing arrived");
        thread::sleep(Duration::from_micros(200));
    }
}

fn at(ns: u64) -> impl Fn() -> io::Result<u64> + Copy {
    move || Ok(ns)
}

fn answer(responder: &Responder, timeline: Option<&Timeline>, now: u64) -> Answered {
    arrive(Answered::Nothing, || {
        responder.answer(timeline, at(now)).unwrap()
    })
}

fn hear(follower: &mut Follower, now: u64) -> Heard {
    arrive(Heard::Nothing, || follower.hear(at(now)).unwrap())
}

const FRESH: Heard = Heard::Answer { restarted: false };
const RESTARTED: Heard = Heard::Answer { restarted: true };

/// One exchange that takes no time, while both clocks stand still.
fn synchronise(
    follower: &mut Follower,
    responder: &Responder,
    timeline: Option<&Timeline>,
    (local, remote): (u64, u64),
) -> Heard {
    follower.ask(at(local)).unwrap();
    assert_eq!(answer(responder, timeline, remote), Answered::Sent);
    hear(follower, local)
}

#[test]
fn samples_stay_exact_for_days_and_across_the_wrap() {
    let responder = Responder::bind(loopback()).unwrap();
    let mut follower = Follower::connect(responder.local_addr().unwrap()).unwrap();
    let timeline = Timeline {
        ssrc: 7,
        timestamp: u32::MAX - 100,
        starts: 3 * SECOND,
    };
    // Remote time is always one second ahead. Before the start, soon after it,
    // and after 30 days, in which the timestamp wrapped many times.
    for played in [
        0,
        1,
        47_999,
        48_000,
        30 * 86_400 * u64::from(SAMPLE_RATE) + 1,
    ] {
        let remote = timeline.due(played).unwrap().max(2 * SECOND);
        let local = remote - SECOND;
        assert_eq!(
            synchronise(&mut follower, &responder, Some(&timeline), (local, remote)),
            FRESH
        );
        assert_eq!(follower.ssrc(), Some(7));
        for frame in [played, played + 1, played + 24_001, played + 480_000] {
            let timestamp = timeline.timestamp.wrapping_add(frame as u32);
            let due = follower.due(7, timestamp, local).unwrap();
            let expected = timeline.due(frame).unwrap() - SECOND;
            assert!(due.ns.abs_diff(expected as i64) <= 1, "{frame}: {due:?}");
        }
        let timestamp = timeline.timestamp.wrapping_add(played as u32);
        assert_eq!(follower.due(8, timestamp, local), None);
        // Far away it could belong to another turn of the counter.
        let far = timestamp.wrapping_add(602 * SAMPLE_RATE);
        assert_eq!(follower.due(7, far, local), None);
    }
    // The stream is over, but the clock goes on.
    let end = (40 * 86_400 * SECOND, 40 * 86_400 * SECOND + SECOND);
    assert_eq!(synchronise(&mut follower, &responder, None, end), FRESH);
    assert_eq!(follower.ssrc(), None);
    assert!(follower.offset(end.0).is_some());
}

#[test]
fn the_error_of_a_due_time_covers_drift_until_then() {
    // The sender's clock is as fast or as slow as it may be.
    for (numerator, denominator) in [(10_005, 10_000), (9_995, 10_000)] {
        let responder = Responder::bind(loopback()).unwrap();
        let mut follower = Follower::connect(responder.local_addr().unwrap()).unwrap();
        let timeline = Timeline {
            ssrc: 1,
            timestamp: 0,
            starts: 100 * SECOND,
        };
        let local = 100 * SECOND;
        assert_eq!(
            synchronise(&mut follower, &responder, Some(&timeline), (local, local)),
            FRESH
        );
        let mut last = 0;
        for ahead in [0_u32, 1, 10, 500] {
            let due = follower.due(1, ahead * SAMPLE_RATE, local).unwrap();
            // When the sender's clock really gets there.
            let truth = local + u64::from(ahead) * SECOND * denominator / numerator;
            assert!(
                due.ns.abs_diff(truth as i64) <= due.error_ns,
                "{ahead} s: {due:?}, but {truth}"
            );
            assert!(due.error_ns <= 501 * US * u64::from(ahead) + 4, "{due:?}");
            assert!(due.error_ns > last);
            last = due.error_ns;
        }
    }
}

#[test]
fn two_speakers_with_different_clocks_agree_on_every_sample() {
    let responder = Responder::bind(loopback()).unwrap();
    let timeline = Timeline {
        ssrc: 5,
        timestamp: 1_000,
        starts: 50 * SECOND,
    };
    // Both ask at the same moment, 49 s by the sender's clock.
    let due: Vec<Due> = [2 * SECOND, 7_000 * SECOND]
        .into_iter()
        .map(|local| {
            let mut follower = Follower::connect(responder.local_addr().unwrap()).unwrap();
            let clocks = (local, 49 * SECOND);
            assert_eq!(
                synchronise(&mut follower, &responder, Some(&timeline), clocks),
                FRESH
            );
            let mut due = follower.due(5, 1_000 + 240, local).unwrap();
            due.ns -= local as i64;
            due
        })
        .collect();
    assert_eq!(due[0], due[1]);
    assert_eq!(due[0].ns, (SECOND + 5 * MS) as i64);
}

#[test]
fn a_speaker_that_slept_rejoins_without_the_old_sample_times() {
    let responder = Responder::bind(loopback()).unwrap();
    let mut follower = Follower::connect(responder.local_addr().unwrap()).unwrap();
    let first = Timeline {
        ssrc: 7,
        timestamp: 1_000,
        starts: 2 * SECOND,
    };
    let sample = first.timestamp + 240;
    let clocks = (SECOND, 2 * SECOND);
    assert_eq!(
        synchronise(&mut follower, &responder, Some(&first), clocks),
        FRESH
    );
    let due = follower.due(first.ssrc, sample, SECOND).unwrap();
    assert_eq!(due.ns, (SECOND + 5 * MS) as i64);

    // The speaker's clock stood still for ten seconds. The same sender now
    // has no stream. Its answer contradicts the old offset even after drift.
    let clocks = (2 * SECOND, 13 * SECOND);
    assert_eq!(
        synchronise(&mut follower, &responder, None, clocks),
        RESTARTED
    );
    assert_eq!(follower.offset(clocks.0).unwrap().ns, (11 * SECOND) as i64);
    assert_eq!(follower.ssrc(), None);
    assert_eq!(follower.due(first.ssrc, sample, clocks.0), None);

    // The new stream happens to use the old timestamp. Only its own SSRC
    // can name the sample, and it is due on the speaker's new time line.
    let next = Timeline {
        ssrc: 8,
        starts: 14 * SECOND,
        ..first
    };
    let clocks = (3 * SECOND, next.starts);
    assert_eq!(
        synchronise(&mut follower, &responder, Some(&next), clocks),
        FRESH
    );
    assert_eq!(follower.due(first.ssrc, sample, clocks.0), None);
    let due = follower.due(next.ssrc, sample, clocks.0).unwrap();
    assert_eq!(due.ns, (clocks.0 + 5 * MS) as i64);
}

#[test]
fn a_restarted_sender_is_another_clock() {
    // Another program can take the port in between. That is rare.
    assert!((0..20).any(|_| restarts()));
}

/// `false` if the port was taken.
fn restarts() -> bool {
    let first = Responder::bind(loopback()).unwrap();
    let address = first.local_addr().unwrap();
    let mut follower = Follower::connect(address).unwrap();
    let clocks = (SECOND, 2 * SECOND);
    assert_eq!(synchronise(&mut follower, &first, None, clocks), FRESH);
    drop(first);
    // Nobody listens. That is no failure of the follower.
    for _ in 0..3 {
        follower.ask(at(SECOND)).unwrap();
        thread::sleep(Duration::from_millis(5));
        assert_eq!(follower.hear(at(SECOND)).unwrap(), Heard::Nothing);
    }
    // The times fit the old clock by chance, but it is not the same one.
    let second = match Responder::bind(address) {
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => return false,
        second => second.unwrap(),
    };
    let clocks = (3 * SECOND, 4 * SECOND);
    assert_eq!(synchronise(&mut follower, &second, None, clocks), RESTARTED);
    assert_eq!(follower.offset(3 * SECOND).unwrap().ns, SECOND as i64);
    assert_eq!(synchronise(&mut follower, &second, None, clocks), FRESH);
    true
}

fn plain() -> UdpSocket {
    let socket = UdpSocket::bind(loopback()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    socket
}

fn question(nonce: u64) -> [u8; MESSAGE_BYTES] {
    let mut bytes = [0; MESSAGE_BYTES];
    bytes[..6].copy_from_slice(b"CsTm\x01\x01");
    bytes[8..16].copy_from_slice(&nonce.to_be_bytes());
    bytes
}

#[test]
fn the_sender_answers_only_exact_questions_in_the_documented_layout() {
    let responder = Responder::bind(loopback()).unwrap();
    let address = responder.local_addr().unwrap();
    let speaker = plain();
    let good = question(0x0102_0304_0506_0708);
    let mut bad: Vec<Vec<u8>> = (0..MESSAGE_BYTES)
        .filter(|at| !(8..16).contains(at))
        .map(|at| {
            let mut bytes = good.to_vec();
            bytes[at] ^= 0x80;
            bytes
        })
        .collect();
    bad.push(Vec::new());
    bad.push(good[..MESSAGE_BYTES - 1].to_vec());
    bad.push([&good[..], &[0]].concat());
    bad.push(vec![0; 1_400]);
    for bytes in bad {
        speaker.send_to(&bytes, address).unwrap();
        assert_eq!(answer(&responder, None, 1), Answered::Dropped, "{bytes:?}");
    }

    let timeline = Timeline {
        ssrc: 0x1122_3344,
        timestamp: 0x10,
        starts: 5,
    };
    speaker.send_to(&good, address).unwrap();
    assert_eq!(
        answer(&responder, Some(&timeline), 2 * SECOND + 6),
        Answered::Sent
    );
    let mut bytes = [0; 2 * MESSAGE_BYTES];
    // The first and only answer, so none of the others had one.
    let (length, from) = speaker.recv_from(&mut bytes).unwrap();
    assert_eq!((length, from), (MESSAGE_BYTES, address));
    let mut expected = good.to_vec();
    expected[5] = 2;
    expected[6] = 1;
    // Chosen at random by the sender.
    expected[16..24].copy_from_slice(&bytes[16..24]);
    expected[24..32].copy_from_slice(&(2 * SECOND + 6).to_be_bytes());
    expected[32..40].copy_from_slice(&(2 * SECOND + 6).to_be_bytes());
    expected[40..44].copy_from_slice(&0x1122_3344_u32.to_be_bytes());
    expected[44..48].copy_from_slice(&(0x10 + 2 * SAMPLE_RATE).to_be_bytes());
    expected[48..56].copy_from_slice(&(2 * SECOND + 5).to_be_bytes());
    assert_eq!(bytes[..length], expected);
}

#[test]
fn a_speaker_takes_only_the_answer_to_its_latest_question() {
    let sender = plain();
    let address = sender.local_addr().unwrap();
    let mut follower = Follower::connect(address).unwrap();
    let ask = |follower: &mut Follower| {
        follower.ask(at(SECOND)).unwrap();
        let mut bytes = [0; MESSAGE_BYTES];
        let (length, from) = sender.recv_from(&mut bytes).unwrap();
        assert_eq!(length, MESSAGE_BYTES);
        assert_eq!(
            bytes,
            question(u64::from_be_bytes(bytes[8..16].try_into().unwrap()))
        );
        // Remote time is three seconds, without a stream.
        bytes[5] = 2;
        bytes[24..32].copy_from_slice(&(3 * SECOND).to_be_bytes());
        bytes[32..40].copy_from_slice(&(3 * SECOND).to_be_bytes());
        (bytes, from)
    };
    let (old, speaker) = ask(&mut follower);
    let (good, _) = ask(&mut follower);
    assert_ne!(old[8..16], good[8..16]);

    let mut bad = vec![
        old.to_vec(),
        good[..55].to_vec(),
        [&good[..], &[0]].concat(),
    ];
    // Not our message, another version, a question, an unknown flag, unused
    // bytes in use, another question, and a stream without its flag.
    for position in [0, 4, 5, 6, 7, 8, 40, 47, 55] {
        let mut bytes = good.to_vec();
        bytes[position] ^= 2;
        bad.push(bytes);
    }
    for bytes in &bad {
        sender.send_to(bytes, speaker).unwrap();
        assert_eq!(hear(&mut follower, SECOND), Heard::Dropped, "{bytes:?}");
        assert_eq!(follower.offset(SECOND), None);
    }
    // The kernel drops what another socket sends, so this never arrives.
    plain().send_to(&good, speaker).unwrap();
    thread::sleep(Duration::from_millis(5));
    assert_eq!(follower.hear(at(SECOND)).unwrap(), Heard::Nothing);

    // The right answer still counts after all of them, but only once.
    sender.send_to(&good, speaker).unwrap();
    assert_eq!(hear(&mut follower, SECOND), FRESH);
    assert_eq!(follower.offset(SECOND).unwrap().ns, 2 * SECOND as i64);
    sender.send_to(&good, speaker).unwrap();
    assert_eq!(hear(&mut follower, SECOND), Heard::Dropped);

    // Times that cannot be true use the question up and change nothing.
    let (mut wrong, _) = ask(&mut follower);
    wrong[32..40].copy_from_slice(&(4 * SECOND).to_be_bytes());
    sender.send_to(&wrong, speaker).unwrap();
    assert_eq!(hear(&mut follower, SECOND), Heard::Dropped);
    assert_eq!(follower.offset(SECOND).unwrap().ns, 2 * SECOND as i64);
}

#[test]
fn lost_music_is_asked_for_only_by_those_who_lately_asked_for_the_time() {
    let responder = Responder::bind(loopback()).unwrap();
    let address = responder.local_addr().unwrap();
    let speaker = plain();
    let wanted = Wanted {
        ssrc: 0x1122_3344,
        first: 0xfffe,
        missing: 0b101,
    };
    let ask = |bytes: &[u8], now: u64| {
        speaker.send_to(bytes, address).unwrap();
        answer(&responder, None, now)
    };
    let bytes = wanted.write();
    // As documented.
    let mut expected = question(0b101);
    expected[5] = 3;
    expected[16..22].copy_from_slice(&[0x11, 0x22, 0x33, 0x44, 0xff, 0xfe]);
    assert_eq!(bytes, expected);

    assert_eq!(ask(&bytes, SECOND), Answered::Dropped);
    assert_eq!(ask(&question(1), SECOND), Answered::Sent);
    // Another socket of the same computer may ask for the music.
    let from = speaker.local_addr().unwrap();
    assert_eq!(ask(&bytes, 5 * SECOND), Answered::Wanted(wanted, from));
    assert_eq!(ask(&bytes, 6 * SECOND), Answered::Dropped);
    // Unused bytes must be zero, as in any other message.
    assert_eq!(ask(&question(1), 6 * SECOND), Answered::Sent);
    for at in 22..MESSAGE_BYTES {
        let mut bytes = bytes;
        bytes[at] = 1;
        assert_eq!(ask(&bytes, 6 * SECOND), Answered::Dropped, "{at}");
    }
}

#[test]
fn only_named_local_addresses_are_used() {
    for address in [
        "0.0.0.0:0",
        "[::]:0",
        "192.0.2.1:9",
        "239.255.0.1:9",
        "255.255.255.255:9",
        "[2001:db8::1]:9",
        "[::ffff:127.0.0.1]:9",
        "[ff02::1]:9",
    ] {
        let address: SocketAddr = address.parse().unwrap();
        for error in [
            Responder::bind(address).err(),
            Follower::connect(address).err(),
        ] {
            let kind = error.map(|error| error.kind());
            assert_eq!(kind, Some(io::ErrorKind::InvalidInput), "{address}");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_raw_clock_starts_near_zero_and_never_goes_back() {
    let clock = cassist_engine::shared_time::RawClock::new().unwrap();
    let mut last = clock.now().unwrap();
    assert!(last < 60 * SECOND);
    for _ in 0..10_000 {
        let now = clock.now().unwrap();
        assert!(now >= last);
        last = now;
    }
}
