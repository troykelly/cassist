// SPDX-License-Identifier: Apache-2.0
//! How a client learns the clock of its server (§9): questions in bursts, and the time filter.
//!
//! All times are microseconds. Ours are those of [`RawTime`](crate::io::RawTime), which no time
//! service bends. The numbers of a server are those of a stranger: odd ones give an odd clock,
//! but never a panic.

mod bursts;
#[cfg(test)]
mod tests;

pub use bursts::{Bursts, Step};

/// In 1 per root of a microsecond: how much the difference in speed wanders.
const DRIFT_WANDER: f64 = 1e-11;
const FORGET: f64 = 2.0;
/// A step is large if it is more than so many times the error of its measurement.
const LARGE: f64 = 3.0;
const LEAST_BEFORE_FORGETTING: u32 = 100;
/// The drift counts once it is so many times larger than its own uncertainty.
const SURE: f64 = 2.0;
const ERROR_SCALE: f64 = 0.5;

/// One question and its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exchange {
    pub client_transmitted: i64,
    pub server_received: i64,
    pub server_transmitted: i64,
    /// When the last byte of the answer was here.
    pub client_received: i64,
}

/// What one exchange says about the other clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measurement {
    /// The clock of the server less ours.
    pub offset: i64,
    /// Half of the way there and back. The offset is wrong by at most that.
    pub max_error: i64,
    pub at: i64,
}

impl Exchange {
    /// `None` for numbers that no clock has.
    pub fn measurement(&self) -> Option<Measurement> {
        let [t1, t2, t3, t4] = [
            self.client_transmitted,
            self.server_received,
            self.server_transmitted,
            self.client_received,
        ]
        .map(i128::from);
        // Division cuts towards zero, as it has to.
        Some(Measurement {
            offset: (((t2 - t1) + (t3 - t4)) / 2).try_into().ok()?,
            max_error: (((t4 - t1) - (t3 - t2)) / 2).try_into().ok()?,
            at: self.client_received,
        })
    }
}

/// The time filter of §9.1, line by line, with its recommended values. The random walk of the
/// offset is 0 there, so it is left out.
///
/// **One for each connection.** Before 100 measurements it forgets nothing, so after a jump of the
/// other clock an old one would be wrong for minutes. And its count is 1 at once, but the times
/// can still be wrong by some milliseconds: call nothing "in sync" in the first 30 seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Filter {
    offset: f64,
    drift: f64,
    p_oo: f64,
    p_od: f64,
    p_dd: f64,
    last_update: i64,
    count: u32,
    use_drift: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            offset: 0.0,
            drift: 0.0,
            p_oo: f64::INFINITY,
            p_od: 0.0,
            p_dd: 0.0,
            last_update: 0,
            count: 0,
            use_drift: false,
        }
    }
}

impl Filter {
    /// `false` if the measurement does not count.
    pub fn update(&mut self, measurement: Measurement) -> bool {
        let Measurement {
            offset: measured,
            max_error,
            at,
        } = measurement;
        if at <= self.last_update || max_error <= 0 {
            return false;
        }
        let dt = at.saturating_sub(self.last_update) as f64;
        self.last_update = at;
        let measured = measured as f64;
        let max_error = max_error as f64;
        let r = (ERROR_SCALE * max_error).powi(2);

        if self.count == 0 {
            self.offset = measured;
            self.p_oo = r;
            self.drift = 0.0;
            self.count = 1;
            return true;
        }
        if self.count == 1 {
            self.drift = (measured - self.offset) / dt;
            self.p_dd = (self.p_oo + r) / (dt * dt);
            self.offset = measured;
            self.p_oo = r;
            self.count = 2;
            return true;
        }

        let offset = self.offset + self.drift * dt;
        let mut p_oo = self.p_oo + 2.0 * self.p_od * dt + self.p_dd * dt * dt;
        let mut p_od = self.p_od + self.p_dd * dt;
        let mut p_dd = self.p_dd + DRIFT_WANDER * DRIFT_WANDER * dt;

        let y = measured - offset;
        if self.count < LEAST_BEFORE_FORGETTING {
            self.count += 1;
        } else if y.abs() > LARGE * max_error {
            p_oo *= FORGET * FORGET;
            p_od *= FORGET * FORGET;
            p_dd *= FORGET * FORGET;
        }

        let s = p_oo + r;
        let k_o = p_oo / s;
        let k_d = p_od / s;
        self.offset = offset + k_o * y;
        self.drift += k_d * y;
        self.p_oo = p_oo - k_o * p_oo;
        self.p_od = p_od - k_d * p_oo;
        self.p_dd = p_dd - k_d * p_od;
        self.use_drift = self.drift * self.drift > SURE * SURE * self.p_dd;
        true
    }

    /// How many measurements it has, up to 100. With none, its times mean nothing.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// How uncertain the offset is, as a standard deviation. It knows only what the exchanges
    /// showed: a way that is always slower in one direction stays unseen.
    pub fn uncertainty_us(&self) -> f64 {
        self.p_oo.max(0.0).sqrt()
    }

    fn drift(&self) -> f64 {
        if self.use_drift {
            self.drift
        } else {
            0.0
        }
    }

    pub fn server_time(&self, ours: i64) -> i64 {
        let since = ours as f64 - self.last_update as f64;
        ours.saturating_add((self.offset + self.drift() * since).round() as i64)
    }

    pub fn client_time(&self, theirs: i64) -> i64 {
        let drift = self.drift();
        let time = theirs as f64 - self.offset + drift * self.last_update as f64;
        (time / (1.0 + drift)).round() as i64
    }
}
