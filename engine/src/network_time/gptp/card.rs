// SPDX-License-Identifier: Apache-2.0
//! The clock of a network card, for the time stamps that it makes.
//!
//! It runs by a crystal of its own and may be set by others, so it is read again and again beside
//! the local clock. **Never tried with a real card.**

use super::line::Line;
use crate::io::RawTime;
use nix::time::{clock_gettime, ClockId};
use std::{fs::File, io, os::fd::AsRawFd, time::Duration};

/// So often it is read. Between two readings, a crystal moves far less than the reading is unsure.
const EVERY_NS: u64 = 125_000_000;
/// The best of so many readings counts: the one during which the least time passed.
const TRIES: usize = 5;
/// A reading that took longer says nothing: this program stood still.
const MOST_NS: u64 = 50_000;

/// Reads the clock of the card once: before, the time of the card, and after.
type Read = Box<dyn FnMut() -> io::Result<[u64; 3]> + Send>;

#[allow(dead_code, reason = "the time stamps of cards are not switched on yet")]
pub(super) struct Card {
    read: Read,
    line: Line,
    next: u64,
    /// By how much the best reading can be wrong.
    unsure: u64,
}

#[allow(dead_code, reason = "the time stamps of cards are not switched on yet")]
impl Card {
    /// `device` is `/dev/ptp` with the number of the card, opened for reading. That needs the
    /// right to read this file, and nothing else.
    pub(super) fn new(device: File) -> Self {
        // As the kernel wants it: the number of the open file is in the name of the clock.
        let clock = ClockId::from_raw((!device.as_raw_fd() << 3) | 3);
        Self::with(Box::new(move || {
            let _open = &device;
            let before = RawTime::now().ns();
            let time = Duration::from(clock_gettime(clock)?).as_nanos() as u64;
            Ok([before, time, RawTime::now().ns()])
        }))
    }

    fn with(read: Read) -> Self {
        Self {
            read,
            line: Line::default(),
            next: 0,
            unsure: 0,
        }
    }

    /// Call it often. It reads the clock only when it is time for it.
    pub(super) fn turn(&mut self, now: u64) -> io::Result<()> {
        if now < self.next {
            return Ok(());
        }
        self.next = now + EVERY_NS;
        let mut best: Option<[u64; 3]> = None;
        for _ in 0..TRIES {
            let found = (self.read)()?;
            let long = |of: &[u64; 3]| of[2].saturating_sub(of[0]);
            if best.as_ref().is_none_or(|best| long(&found) < long(best)) {
                best = Some(found);
            }
        }
        let Some([before, time, after]) = best else {
            return Ok(());
        };
        let long = after.saturating_sub(before);
        if long <= MOST_NS {
            let middle = before + long / 2;
            self.unsure = long / 2 + 1;
            // By the clock of the card, because that is what will be asked for.
            self.line
                .add(time, middle.wrapping_sub(time) as i64, self.unsure);
        }
        Ok(())
    }

    /// The local time of a time stamp of the card, and by how much that can be wrong. `None` while
    /// its clock is not known, and after it was set.
    pub(super) fn local(&self, stamp: u64) -> Option<(u64, u64)> {
        if !self.line.is_certain() {
            return None;
        }
        let found = self.line.mapping(stamp, self.unsure)?;
        Some((stamp.checked_add_signed(found.offset)?, found.error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// The clock of the card runs 40 millionths faster, counts from anywhere, and each reading
    /// takes 1 to 3 us, or once in a while far longer.
    #[test]
    fn a_time_stamp_of_the_card_becomes_local_time() {
        const SECOND: u64 = 1_000_000_000;
        let state = Arc::new(Mutex::new((1_000 * SECOND, 7_u64, 0_i64)));
        let card = |at: u64, set: i64| (at + at / 25_000).wrapping_add_signed(5_000 + set);
        let shared = Arc::clone(&state);
        let mut reader = Card::with(Box::new(move || {
            let (now, random, set) = &mut *shared.lock().unwrap();
            *random ^= *random << 13;
            *random ^= *random >> 7;
            *random ^= *random << 17;
            let long = match *random % 50 {
                0 => 200_000,
                more => 1_000 + more * 40,
            };
            let before = *now;
            *now += long;
            Ok([before, card(before + long * 2 / 3, *set), *now])
        }));
        for turn in 0..400 {
            let now = {
                let (now, _, set) = &mut *state.lock().unwrap();
                *now += SECOND / 40;
                if turn == 300 {
                    *set = -3_000_000;
                }
                *now
            };
            let set = state.lock().unwrap().2;
            reader.turn(now).unwrap();
            // A message that came just before.
            let came = now - 40_000;
            match reader.local(card(came, set)) {
                Some((local, unsure)) => {
                    assert!(
                        local.abs_diff(came) <= unsure,
                        "{turn}: {local} {came} {unsure}"
                    );
                    assert!(unsure < 3_000, "{turn}: {unsure}");
                }
                // It is read at every fifth turn, and speaks after twelve readings. After it was
                // set, three readings in a row show that, and are the first ones of the new time.
                None => assert!(turn < 60 || (300..365).contains(&turn), "{turn}"),
            }
        }
    }

    #[test]
    fn a_file_that_is_no_clock_is_an_error() {
        let mut reader = Card::new(File::open("/dev/null").unwrap());
        assert!(reader.turn(1).is_err());
    }
}
