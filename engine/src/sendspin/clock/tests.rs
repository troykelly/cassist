// SPDX-License-Identifier: Apache-2.0

use super::*;

struct Dice(u64);

impl Dice {
    fn throw(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// From 0 to 1.
    fn part(&mut self) -> f64 {
        (self.throw() >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// The expected numbers were made by the filter of aiosendspin 14.0.1, which shares no code
/// with this one, from the same measurements. They include a jump of the other clock.
#[test]
fn it_agrees_with_an_independent_filter() {
    let expected = [
        (1, 5_005_000_514, -514, 725),
        (2, 5_005_000_907, -907, 134),
        (3, 5_005_001_027, -1_027, 688),
        (50, 5_005_019_292, -19_092, 97),
        (100, 5_005_038_264, -38_063, 68),
        (130, 5_005_049_745, -49_543, 81),
        (131, 5_005_052_302, -52_078, 162),
        (135, 5_005_102_243, -101_523, 164),
        (160, 5_005_111_314, -111_098, 226),
    ];
    // How uncertain the drift is, and whether it counts. These come from the C++ filter of the
    // authors of the specification (github.com/Sendspin/time-filter, 26 December 2026), run with the
    // same measurements. It gives the same times as above, too.
    let of_drift = [
        (1, 0.0, false),
        (2, 6.512_285_989_912_388_5e-9, false),
        (3, 5.009_855_994_349_538e-9, false),
        (50, 1.561_386_515_881_295_6e-13, true),
        (100, 4.536_932_955_515_582e-14, true),
        (130, 5.395_931_131_701_107e-14, true),
        (131, 2.143_786_756_071_911_7e-13, true),
        (135, 5.756_513_885_654_116_5e-12, true),
        (160, 7.055_835_509_232_627_5e-12, true),
    ];
    let mut dice = Dice(0x5eed);
    let mut filter = Filter::default();
    let mut at = 1_000_000;
    let mut found = Vec::new();
    for count in 1..=160 {
        at += 9_000_000 + (dice.throw() % 1_000_000) as i64;
        let max_error = 200 + (dice.throw() % 3_000) as i64;
        // Rounded down, as Python does.
        let noise = (dice.throw() % (2 * max_error as u64 + 1)) as i64 - max_error;
        let mut offset = 5_000_000_000 + at * 40 / 1_000_000 + noise.div_euclid(2);
        if count > 130 {
            offset += 50_000;
        }
        assert!(filter.update(Measurement {
            offset,
            max_error,
            at
        }));
        // Check both sides of the first transition, not just the settled clock.
        if matches!(count, 6 | 7) {
            assert_eq!(filter.use_drift, count == 7, "exchange {count}");
        }
        if let Some((_, p_dd, use_drift)) = of_drift.iter().find(|one| one.0 == count) {
            let off = (filter.p_dd - p_dd).abs();
            assert!(off <= p_dd * 1e-12, "{count}: {}", filter.p_dd);
            assert_eq!(filter.use_drift, *use_drift, "{count}");
        }
        if expected.iter().any(|(wanted, ..)| *wanted == count) {
            found.push((
                count,
                filter.server_time(at + 5_000_000) - at,
                filter.client_time(5_000_000_000 + at) - at,
                // As Python rounds.
                filter.uncertainty_us().round_ties_even() as i64,
            ));
        }
    }
    assert_eq!(found, expected);
}

#[test]
fn a_measurement_that_cannot_be_does_not_count() {
    let mut filter = Filter::default();
    let good = Measurement {
        offset: 7,
        max_error: 1,
        at: 10,
    };
    assert!(!filter.update(Measurement {
        max_error: 0,
        ..good
    }));
    assert!(!filter.update(Measurement { at: 0, ..good }));
    assert_eq!(filter.count(), 0);
    assert!(filter.update(good));
    // The same moment again, and an earlier one.
    assert!(!filter.update(good));
    assert!(!filter.update(Measurement { at: 9, ..good }));
    assert_eq!((filter.count(), filter.server_time(10)), (1, 17));
    assert_eq!(filter.client_time(17), 10);

    let exchange = |numbers: [i64; 4]| {
        Exchange {
            client_transmitted: numbers[0],
            server_received: numbers[1],
            server_transmitted: numbers[2],
            client_received: numbers[3],
        }
        .measurement()
    };
    let measured = exchange([0, 1_000, 1_010, 50]).unwrap();
    assert_eq!((measured.offset, measured.max_error), (980, 20));
    // Cut towards zero.
    assert_eq!(exchange([0, -1, 0, 0]).unwrap().offset, 0);
    assert_eq!(exchange([i64::MAX, i64::MIN, i64::MIN, i64::MAX]), None);
}

/// Whatever a server says, the times stay numbers, and nothing panics.
#[test]
fn wild_numbers_do_no_harm() {
    let mut dice = Dice(7);
    let odd = [i64::MIN, i64::MIN + 1, -1, 0, 1, i64::MAX - 1, i64::MAX];
    for _ in 0..2_000 {
        let mut filter = Filter::default();
        let mut now = 0_i64;
        for _ in 0..12 {
            now = now.saturating_add((dice.throw() % 1_000_000) as i64);
            let mut number = || match dice.throw() % 3 {
                0 => odd[(dice.throw() % 7) as usize],
                1 => dice.throw() as i64,
                _ => now,
            };
            let exchange = Exchange {
                client_transmitted: now,
                server_received: number(),
                server_transmitted: number(),
                client_received: now.saturating_add(50),
            };
            if let Some(measurement) = exchange.measurement() {
                filter.update(measurement);
            }
            let _ = filter.client_time(filter.server_time(now));
            let _ = filter.client_time(number());
        }
    }
}

/// A made-up network and two clocks. Returns the largest error after `settled` seconds, in
/// microseconds, and how many questions were asked.
fn simulate(
    dice: &mut Dice,
    (seconds, settled): (i64, i64),
    warms: bool,
    delay: impl Fn(&mut Dice) -> f64,
) -> (f64, u32) {
    /// Of the other clock: 60 millionths faster, which is more than usual.
    const SPEED: f64 = 1.000_06;
    // It gets warm: 3 millionths more within the first 20 minutes, evenly.
    let server = |time: f64| {
        let warm = time.min(1.2e9);
        let gained = 3e-6 * (warm * warm / 2.4e9 + (time - warm));
        1e12 + time * SPEED + if warms { gained } else { 0.0 }
    };
    let mut bursts = Bursts::default();
    let mut filter = Filter::default();
    let (mut now, mut asked, mut worst) = (1_000_000_i64, 0, 0_f64);
    let mut begins = Vec::new();
    for step in 0.. {
        assert!(step < 100_000, "it does not get on");
        if now >= seconds * 1_000_000 {
            break;
        }
        let step = bursts.step(now);
        if begins.last() != bursts.began.as_ref() {
            begins.extend(bursts.began);
        }
        match step {
            Step::Wait(until) => {
                assert!(until > now);
                now = until;
            }
            Step::Ask => {
                asked += 1;
                bursts.asked(now);
                let there = now as f64 + delay(dice);
                let answered = there + 40.0;
                let here = answered + delay(dice);
                let exchange = Exchange {
                    client_transmitted: now,
                    server_received: server(there) as i64,
                    server_transmitted: server(answered) as i64,
                    client_received: here as i64,
                };
                if exchange.client_received < now + 2_000_000 {
                    now = exchange.client_received;
                    if let Some(measurement) = bursts.answered(exchange) {
                        filter.update(measurement);
                    }
                }
            }
        }
        if now > settled * 1_000_000 {
            // Also in between, up to the next burst.
            for later in [0, 4_500_000, 9_000_000] {
                let time = now + later;
                worst = worst.max((filter.server_time(time) as f64 - server(time as f64)).abs());
            }
        }
    }
    assert!(begins.windows(2).all(|two| two[1] - two[0] <= 10_000_000));
    (worst, asked)
}

/// The limits were written before the first run: half of what a player may be wrong by at rest
/// with a cable, and all of it with a restless radio network.
#[test]
fn it_learns_the_other_clock() {
    let mut dice = Dice(1);
    for round in 0..20 {
        let warms = round % 2 == 1;
        let (worst, asked) = simulate(&mut dice, (1_800, 120), warms, |dice| {
            150.0 + 100.0 * dice.part()
        });
        assert!(worst < 500.0, "cable: {worst}");
        // Never more than about one question each second at rest.
        assert!(asked < 1_800, "{asked}");
        let (worst, _) = simulate(&mut dice, (1_800, 120), warms, |dice| {
            // Mostly quick, sometimes very late.
            1_000.0 - 3_000.0 * (1.0 - dice.part()).ln()
        });
        assert!(worst < 1_000.0, "radio: {worst}");
    }
}

fn answer(bursts: &mut Bursts, asked: i64, way: i64) -> Option<Measurement> {
    bursts.answered(Exchange {
        client_transmitted: asked,
        server_received: asked + way,
        server_transmitted: asked + way,
        client_received: asked + 2 * way,
    })
}

#[test]
fn only_the_best_of_a_complete_burst_counts() {
    let mut bursts = Bursts::default();
    let mut now = 5;
    for (index, way) in [900, 800, 0, 300, 700, 300, 600, 500]
        .into_iter()
        .enumerate()
    {
        assert_eq!(bursts.step(now), Step::Ask);
        bursts.asked(now);
        // It waits for the answer, and one to another question changes nothing.
        assert_eq!(bursts.step(now), Step::Wait(now + PATIENCE));
        assert_eq!(answer(&mut bursts, now - 1, 1), None);
        let best = answer(&mut bursts, now, way);
        assert_eq!(best.map(|best| best.max_error), (index == 7).then_some(300));
        // The same answer again.
        assert_eq!(answer(&mut bursts, now, 1), None);
        now += 2 * way + 1;
    }
    // The next one begins at its time, counted from the beginning.
    assert_eq!(bursts.step(now), Step::Wait(5 + 1_000_000));
    assert_eq!(bursts.step(5 + 1_000_000), Step::Ask);
}

const PATIENCE: i64 = 2_000_000;

#[test]
fn a_burst_with_a_late_answer_gives_nothing() {
    let mut bursts = Bursts::default();
    assert_eq!(bursts.step(0), Step::Ask);
    bursts.asked(0);
    assert_eq!(answer(&mut bursts, 0, 10), None);
    assert_eq!(bursts.step(20), Step::Ask);
    bursts.asked(20);
    assert_eq!(bursts.step(20 + PATIENCE - 1), Step::Wait(20 + PATIENCE));
    // Too late: a new burst begins, because its time has come.
    assert_eq!(bursts.step(20 + PATIENCE), Step::Ask);
    bursts.asked(20 + PATIENCE);
    assert_eq!(answer(&mut bursts, 20, PATIENCE), None);
    assert_eq!(bursts.burst.unwrap().answers, 0);

    // Each answer just in time: the burst ends before the next one would be late.
    let mut bursts = Bursts::default();
    let (mut now, mut asked, mut begins) = (0, None, Vec::new());
    for _ in 0..200 {
        let step = bursts.step(now);
        if begins.last() != bursts.began.as_ref() {
            begins.extend(bursts.began);
        }
        match step {
            Step::Ask => {
                bursts.asked(now);
                asked = Some(now);
            }
            // Whatever comes first: the answer, or the end of the patience.
            Step::Wait(until) => match asked {
                Some(time) if time + PATIENCE - 1 < until => {
                    now = time + PATIENCE - 1;
                    asked = None;
                    assert_eq!(answer(&mut bursts, time, 1), None);
                }
                _ => {
                    now = until;
                    asked = None;
                }
            },
        }
    }
    assert!(begins.len() > 10, "{begins:?}");
    assert!(
        begins.windows(2).all(|two| two[1] - two[0] == 9_000_000),
        "{begins:?}"
    );
    // An answer right at the end: no question more in this burst.
    let mut bursts = Bursts::default();
    assert_eq!(bursts.step(0), Step::Ask);
    bursts.asked(0);
    assert_eq!(answer(&mut bursts, 0, 1), None);
    assert_eq!(bursts.step(9_000_000), Step::Ask);
    assert_eq!(bursts.began, Some(9_000_000));
}

#[test]
fn a_burst_that_was_stopped_begins_anew_at_its_time() {
    let mut bursts = Bursts::default();
    assert_eq!(bursts.step(0), Step::Ask);
    bursts.asked(0);
    bursts.stop();
    assert_eq!(answer(&mut bursts, 0, 1), None);
    assert_eq!(bursts.step(1), Step::Wait(1_000_000));
}

/// Found in review: a thread that was held up hands over a late answer before it asks what to do.
#[test]
fn a_late_answer_does_not_count_either_way() {
    let mut bursts = Bursts::default();
    assert_eq!(bursts.step(0), Step::Ask);
    bursts.asked(0);
    assert_eq!(answer(&mut bursts, 0, 1_250_000), None);
    assert_eq!(bursts.burst.map(|burst| burst.answers), None);
    // The last moment that still counts, and the first that does not.
    for (way, is_open) in [(999_999, true), (1_000_000, false)] {
        let mut bursts = Bursts::default();
        assert_eq!(bursts.step(0), Step::Ask);
        bursts.asked(0);
        answer(&mut bursts, 0, way);
        assert_eq!(bursts.burst.is_some(), is_open, "{way}");
    }
    // In time for the question, but the burst is over.
    let mut bursts = Bursts::default();
    assert_eq!(bursts.step(0), Step::Ask);
    bursts.asked(8_500_000);
    answer(&mut bursts, 8_500_000, 250_000);
    assert!(bursts.burst.is_none());
}
