// SPDX-License-Identifier: Apache-2.0
//! When to ask a server for its time.

use super::{Exchange, Measurement};

/// Questions in a burst. Each waits for the answer to the one before.
const QUESTIONS: u8 = 8;
/// From the beginning of one burst to that of the next. At most 10 seconds are allowed, and
/// whoever asks can be late.
const APART: i64 = 9_000_000;
/// The same for the first ones, so that the filter settles soon.
const APART_AT_FIRST: i64 = 1_000_000;
const FIRST: u32 = 5;
/// An answer that takes longer ends the burst.
const PATIENCE: i64 = 2_000_000;

/// What to do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send `client/time`, and tell its time to [`Bursts::asked`].
    Ask,
    /// Nothing before this moment, unless an answer comes.
    Wait(i64),
}

/// Asks in bursts, and finds the best answer of each. One for each connection.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bursts {
    /// When the last one began.
    pub(super) began: Option<i64>,
    /// How many bursts gave something.
    good: u32,
    /// `None` between two bursts.
    pub(super) burst: Option<Burst>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Burst {
    pub(super) answers: u8,
    /// The time of the question that has no answer yet.
    open: Option<i64>,
    best: Option<Measurement>,
}

impl Bursts {
    fn apart(&self) -> i64 {
        if self.good < FIRST {
            APART_AT_FIRST
        } else {
            APART
        }
    }

    pub fn step(&mut self, now: i64) -> Step {
        if let Some(burst) = self.burst {
            // However slow the answers are, the next burst may not be late.
            let end = self.began.unwrap_or(now).saturating_add(APART);
            match burst.open {
                None if now < end => return Step::Ask,
                None => {}
                Some(asked) => {
                    let until = asked.saturating_add(PATIENCE).min(end);
                    if now < until {
                        return Step::Wait(until);
                    }
                }
            }
            self.stop();
        }
        let next = self.began.map(|began| began.saturating_add(self.apart()));
        if let Some(next) = next.filter(|next| now < *next) {
            return Step::Wait(next);
        }
        self.began = Some(now);
        self.burst = Some(Burst::default());
        Step::Ask
    }

    /// A question has just gone out, with this time in it.
    pub fn asked(&mut self, client_transmitted: i64) {
        if let Some(burst) = &mut self.burst {
            burst.open = Some(client_transmitted);
        }
    }

    /// Takes an answer. Gives a measurement for the filter once a burst is complete. One that
    /// nobody waits for any more is left out.
    pub fn answered(&mut self, exchange: Exchange) -> Option<Measurement> {
        let burst = self.burst.as_mut()?;
        let asked = burst.open?;
        if asked != exchange.client_transmitted {
            return None;
        }
        // Also if nobody has called `step` since then, because the thread was held up.
        let end = self.began.unwrap_or(asked).saturating_add(APART);
        if exchange.client_received >= asked.saturating_add(PATIENCE).min(end) {
            self.stop();
            return None;
        }
        burst.open = None;
        burst.answers += 1;
        let better = exchange
            .measurement()
            .filter(|new| new.max_error > 0)
            .filter(|new| burst.best.is_none_or(|old| new.max_error < old.max_error));
        burst.best = better.or(burst.best);
        if burst.answers < QUESTIONS {
            return None;
        }
        let best = burst.best;
        self.burst = None;
        self.good = self.good.saturating_add(u32::from(best.is_some()));
        best
    }

    /// Ends a burst without a result, also when nothing may be sent for a while. The next one
    /// comes at its time.
    pub fn stop(&mut self) {
        self.burst = None;
    }
}
