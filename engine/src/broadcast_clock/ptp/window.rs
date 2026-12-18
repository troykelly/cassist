//! Advisory MONOTONIC opportunity for one 48-frame AES67 packet. No permit,
//! pacing, authority, timestamp collection or transport is provided here.

use crate::broadcast_clock::{BroadcastClock, Epoch, Error as ClockError};

/// Positive conservative bounds from the trusted route owner, not defaults.
/// Both delay bounds cover the same interval from the decision clock sample
/// to the chosen wire boundary, in TAI and MONOTONIC units respectively.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub min_lead_ns: u64,
    pub max_lead_ns: u64,
    pub wire_delay_ns: u64,
    pub monotonic_delay_ns: u64,
    pub read_error_ns: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Clock(ClockError),
    NotPtp,
    InvalidBudget,
    Infeasible,
    Late,
    NeedsRefresh,
    Overflow,
}

/// Inclusive absolute nanoseconds in the capture's MONOTONIC domain.
/// Discard on any new observation, loss, route change or invalidation.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Window {
    earliest: u64,
    latest: u64,
}

impl Window {
    pub fn earliest_ns(&self) -> u64 {
        self.earliest
    }
    pub fn latest_ns(&self) -> u64 {
        self.latest
    }
}

/// Use the first programme frame's fixed presentation phase, not RTP low
/// bits, render time or packet arrival. Recompute at the actual decision;
/// `earliest_ns() == now_ns` is necessary but not sufficient for egress.
pub fn packet_window(
    clock: &mut BroadcastClock,
    epoch: Epoch,
    now_ns: u64,
    first_frame: u64,
    budget: Budget,
) -> Result<Window, Error> {
    let binding = clock.qualified(epoch, now_ns).map_err(Error::Clock)?;
    if !binding.ptp_only {
        return Err(Error::NotPtp);
    }
    let sample = binding.latest.expect("qualified correlation");
    let last_frame = first_frame.checked_add(47).ok_or(Error::Overflow)?;
    let first = clock
        .network_time(epoch, now_ns, first_frame)
        .map_err(Error::Clock)?;
    let last = clock
        .network_time(epoch, now_ns, last_frame)
        .map_err(Error::Clock)?;
    let Budget {
        min_lead_ns,
        max_lead_ns,
        wire_delay_ns,
        monotonic_delay_ns,
        read_error_ns,
    } = budget;
    if min_lead_ns == 0
        || max_lead_ns < min_lead_ns
        || wire_delay_ns == 0
        || monotonic_delay_ns == 0
        || read_error_ns == 0
    {
        return Err(Error::InvalidBudget);
    }

    // Products fit in u128 and all sums/differences of these u64 terms fit
    // in i128. Only convert back after intersection; a negative early edge
    // is not a wrapped deadline. Round uncertainty outwards, never down.
    let cfg = clock.config;
    let age = cfg.max_age_ns.get();
    let drift = (u128::from(age) * u128::from(cfg.max_rate_error_ppb)).div_ceil(1_000_000_000);
    let read = i128::from(read_error_ns);
    let now_error = i128::from(sample.error_ns) + drift as i128 + read;
    let phase = i128::from(cfg.max_error_ns.get());
    let uncertainty = phase + now_error;
    let mono = i128::from(sample.monotonic_ns);
    let tai = i128::from(sample.network_ns);
    let wire = i128::from(wire_delay_ns);
    let delay = i128::from(monotonic_delay_ns);
    let base = mono + i128::from(first) - tai;
    let open = base + uncertainty - i128::from(max_lead_ns);
    let close = base - uncertainty - wire - i128::from(min_lead_ns);
    let expiry = mono + i128::from(age) - read - delay;
    if open > close || expiry < mono + read {
        return Err(Error::Infeasible);
    }

    let limit = i128::from(u64::MAX);
    if i128::from(first) < phase || i128::from(last) + phase > limit || open > limit {
        return Err(Error::Overflow);
    }
    let earliest = open.max(mono + read).max(i128::from(now_ns));
    if close < earliest {
        return Err(Error::Late);
    }
    if earliest > expiry {
        return Err(Error::NeedsRefresh);
    }
    let latest = close.min(expiry);
    // The complete delay must fit both clock domains, not just the wake.
    if latest + read + delay > limit
        || tai + earliest - mono < now_error
        || tai + latest - mono + now_error + wire > limit
    {
        return Err(Error::Overflow);
    }
    Ok(Window {
        earliest: u64::try_from(earliest).map_err(|_| Error::Overflow)?,
        latest: u64::try_from(latest).map_err(|_| Error::Overflow)?,
    })
}
