// SPDX-License-Identifier: Apache-2.0
//! The time of a network clock (PTP) on this computer, with a limit of its error.
//!
//! See `engine/network-time.md`. Local times are
//! [`RawTime`]. Network times are nanoseconds since the start of 1970 on the
//! scale of the grandmaster, normally TAI, which has no leap seconds. This sets no clock.

mod date;
mod estimate;
mod filter;
mod follower;
mod gptp;
mod message;
mod run;
mod shared;

use crate::{
    broadcast_clock::Domain,
    io::{Moment, RawTime},
};
use estimate::Mapping;
use shared::Shared;
use std::{io, sync::Arc};

pub use gptp::{GptpAnnounce, GptpSettings, GptpStatus, Link, Neighbour};
pub use run::Settings;

const BILLION: i128 = 1_000_000_000;
/// TAI is so far ahead of UTC since 2017.
const TAI_AHEAD_NS: u64 = 37_000_000_000;
/// How far from the last turn of the follower a time may lie.
const REACH_NS: u64 = 10_000_000_000;
const FRESH_NS: u128 = 1_000_000_000;

/// The network clock that is followed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Source {
    /// `time_base` is new after a jump and with another grandmaster. Then everything that was
    /// worked out from this clock must be worked out again.
    pub domain: Domain,
    /// TAI minus UTC in seconds, if the grandmaster knows it.
    pub utc_offset: Option<i16>,
    /// `false`: it counts from anywhere, and its time is no date.
    pub is_tai: bool,
    /// The grandmaster says that its time comes from a primary reference.
    pub time_traceable: bool,
    /// The same about its speed.
    pub frequency_traceable: bool,
    /// `clockAccuracy` as the grandmaster announces it. 0xFE means unknown.
    pub accuracy: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    /// No clock was found yet.
    Searching,
    /// One was found, but it is not known well enough.
    Settling(Source),
    /// It is known as well as was asked for. With gPTP, the error is no proved limit, see
    /// [`Clock::follow_gptp`].
    Locked(Source),
    /// It was locked. Now it is not heard, or not exact enough, or a message contradicts it.
    /// Its time goes on at the last speed for a while. The error is an expectation then and
    /// no limit. This is no lock.
    Holding(Source),
    /// There was one, and it is gone.
    Lost,
}

/// A network time. The true one is at most `error_ns` away while the state is `Locked`, if the grandmaster is
/// right. While it is `Holding`, that is an expectation, and with gPTP always.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Time {
    pub ns: u64,
    pub error_ns: u64,
}

/// The time of day on the TAI scale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Tai {
    pub ns: u64,
    /// `false`: from this computer's own time of day, which can be wrong by any amount.
    pub from_network: bool,
}

/// A clock that is followed on its own thread, until the last copy of this is dropped.
///
/// Its calls copy a few numbers. They never wait and take no lock, so the renderer may ask.
#[derive(Clone)]
pub struct Clock {
    shared: Arc<Shared>,
    reach: u64,
    /// `None` for a clock without a thread.
    end: Option<Arc<run::End>>,
    /// Only for gPTP.
    gptp: Option<gptp::Shown>,
}

impl Clock {
    /// Starts to follow. Needs the right to use ports 319 and 320.
    pub fn follow(settings: Settings) -> io::Result<Self> {
        run::follow(settings)
    }

    /// Starts to follow the clock of AVB and Milan. `socket` is a raw one for the protocol
    /// 0x88F7, on the network card of the sound. Only one follower for each card.
    /// Give it a fresh socket that has never sent frames and has no other users.
    ///
    /// **Here `Locked` is no promise about the error.** It is an expectation, because nobody knows by
    /// how much the time stamps of the kernel are off.
    pub fn follow_gptp(
        socket: cassist_raw_ethernet::Socket,
        settings: GptpSettings,
    ) -> io::Result<Self> {
        gptp::follow(socket, settings)
    }

    /// What is known about the network of the clock, also without a lock. `None` for another
    /// kind of clock. Takes a lock, so it is not for the renderer.
    pub fn gptp_status(&self) -> Option<GptpStatus> {
        self.gptp.as_ref().map(gptp::shown)
    }

    /// One for tests, without a network: network time is local time plus `offset_ns`.
    pub fn made_up(state: State, offset_ns: i64, error_ns: u64) -> Self {
        let clock = Self::new(u64::MAX);
        clock.make_up(state, offset_ns, error_ns);
        clock
    }

    /// Changes a clock from [`Self::made_up`].
    pub fn make_up(&self, state: State, offset_ns: i64, error_ns: u64) {
        let mapping = Mapping {
            at: 0,
            offset: offset_ns,
            error: error_ns,
            rate: 0,
            rate_error: 0,
        };
        let is_known = matches!(state, State::Locked(_) | State::Holding(_));
        self.publish(state, is_known.then_some(mapping));
    }

    fn new(reach: u64) -> Self {
        Self {
            shared: Arc::new(Shared::new()),
            reach,
            end: None,
            gptp: None,
        }
    }

    fn publish(&self, state: State, mapping: Option<Mapping>) {
        self.shared.publish(state, mapping);
    }

    pub fn state(&self) -> State {
        self.shared.read().0
    }

    /// The state and the network time at a local time, which belong together. If they are
    /// asked for one after the other, a jump can lie between them.
    pub fn read(&self, at: RawTime) -> (State, Option<Time>) {
        let (state, mapping) = self.shared.read();
        let time = mapping.and_then(|mapping| network_time(&mapping, self.reach, at));
        (state, time)
    }

    /// Network time at a local time. `None` unless locked or held, and for a time more than ten
    /// seconds away.
    pub fn network_at(&self, at: RawTime) -> Option<Time> {
        self.read(at).1
    }

    /// Local time at a network time, for example when to send or play.
    pub fn local_at(&self, network_ns: u64) -> Option<Moment> {
        self.find(network_ns).1
    }

    /// The same with the state that belongs to it.
    pub fn find(&self, network_ns: u64) -> (State, Option<Moment>) {
        let (state, mapping) = self.shared.read();
        let time = mapping.and_then(|mapping| local_time(&mapping, self.reach, network_ns));
        (state, time)
    }

    /// Always gives a time of day, for example for a version number or a planned change.
    /// Never use it for sound.
    pub fn tai_now(&self) -> io::Result<Tai> {
        let (state, time) = self.read(RawTime::now());
        let is_date =
            matches!(state, State::Locked(source) | State::Holding(source) if source.is_tai);
        if let Some(time) = time.filter(|_| is_date) {
            return Ok(Tai {
                ns: time.ns,
                from_network: true,
            });
        }
        Ok(Tai {
            ns: date::utc_now()? + TAI_AHEAD_NS,
            from_network: false,
        })
    }
}

fn network_time(mapping: &Mapping, reach: u64, at: RawTime) -> Option<Time> {
    let away = i128::from(at.ns()) - i128::from(mapping.at);
    let ns = i128::from(at.ns())
        + i128::from(mapping.offset)
        + (away * i128::from(mapping.rate)).div_euclid(BILLION);
    time(ns, mapping, away, reach)
}

fn local_time(mapping: &Mapping, reach: u64, network_ns: u64) -> Option<Moment> {
    let passed = i128::from(network_ns) - i128::from(mapping.offset) - i128::from(mapping.at);
    let away = (passed * BILLION).div_euclid(BILLION + i128::from(mapping.rate));
    let time = time(i128::from(mapping.at) + away, mapping, away, reach)?;
    Some(Moment {
        at: RawTime::from_ns(time.ns),
        error_ns: time.error_ns,
    })
}

fn time(ns: i128, mapping: &Mapping, away: i128, reach: u64) -> Option<Time> {
    if away.unsigned_abs() > u128::from(reach) {
        return None;
    }
    // The state is new about every tenth of a second. If it is old, the follower stood still,
    // and what it learned about the speed is not trusted beyond that.
    // A made-up clock has no follower that could stand still.
    let fresh = if reach == u64::MAX {
        u128::MAX
    } else {
        FRESH_NS
    };
    let trusted = away.unsigned_abs().min(fresh);
    let beyond = away.unsigned_abs() - trusted;
    let drift = trusted * u128::from(mapping.rate_error)
        + beyond * u128::from(mapping.rate_error + 2 * estimate::WIDE as u64);
    let error = u128::from(mapping.error) + drift.div_ceil(BILLION as u128);
    // Both clocks differ by at most 0.1 %, and one ns was rounded away.
    let error = error + error.div_ceil(1_000) + 1;
    Some(Time {
        ns: u64::try_from(ns).ok()?,
        error_ns: u64::try_from(error).ok()?,
    })
}

/// The media clock of AES67 and ST 2110: frames since the start of 1970 on the network
/// clock. Always use this, so that nobody rounds in another way.
pub mod media {
    /// The nearest frame.
    pub fn frame_at(network_ns: u64, rate: u32) -> u64 {
        nearest(network_ns, u64::from(rate), 1_000_000_000)
    }

    /// The nearest ns. [`frame_at`] gives the same frame back.
    pub fn time_of(frame: u64, rate: u32) -> u64 {
        nearest(frame, 1_000_000_000, u64::from(rate.max(1)))
    }

    fn nearest(value: u64, times: u64, by: u64) -> u64 {
        let by = u128::from(by);
        let product = u128::from(value) * u128::from(times);
        u64::try_from((product + by / 2) / by).unwrap_or(u64::MAX)
    }

    /// The RTP timestamp of a frame. `offset` is the one from the SDP, `mediaclk:direct`.
    pub fn rtp_timestamp(frame: u64, offset: u32) -> u32 {
        (frame as u32).wrapping_add(offset)
    }

    /// The frame with this RTP timestamp that is nearest to `near`, for example to the frame
    /// of now. `None` before the first frame of all.
    pub fn rtp_frame(timestamp: u32, offset: u32, near: u64) -> Option<u64> {
        let away = timestamp.wrapping_sub(rtp_timestamp(near, offset)) as i32;
        near.checked_add_signed(away.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broadcast_clock::Profile;

    fn source() -> Source {
        Source {
            domain: Domain {
                profile: Profile::Aes67Ptp,
                number: 0,
                grandmaster: [1; 8],
                time_base: 1,
            },
            utc_offset: Some(37),
            is_tai: true,
            time_traceable: false,
            frequency_traceable: false,
            accuracy: 0xfe,
        }
    }

    #[test]
    fn both_directions_agree_within_their_errors() {
        let clock = Clock::new(REACH_NS);
        assert_eq!(clock.network_at(RawTime::from_ns(5)), None);
        for rate in [0, 300_000, -300_000] {
            let mapping = Mapping {
                at: 50_000_000_000,
                offset: 1_800_000_000_000_000_000,
                error: 20_000,
                rate,
                rate_error: 5_000,
            };
            clock.publish(State::Locked(source()), Some(mapping));
            for local in [41_000_000_000, 50_000_000_000, 59_999_999_999] {
                let network = clock.network_at(RawTime::from_ns(local)).unwrap();
                let back = clock.local_at(network.ns).unwrap();
                assert!(back.at.ns().abs_diff(local) <= 1, "{rate} {local}");
                assert!((20_000..18_200_000).contains(&network.error_ns));
            }
            assert_eq!(clock.network_at(RawTime::from_ns(61_000_000_000)), None);
        }
        clock.publish(State::Lost, None);
        assert_eq!(clock.network_at(RawTime::from_ns(50_000_000_000)), None);
    }

    #[test]
    fn a_made_up_clock_does_what_it_is_told() {
        let clock = Clock::made_up(State::Locked(source()), 1_000, 5);
        assert_eq!(
            clock.network_at(RawTime::from_ns(u64::MAX / 2)).unwrap().ns,
            u64::MAX / 2 + 1_000
        );
        assert!(
            clock
                .network_at(RawTime::from_ns(3_600_000_000_000))
                .unwrap()
                .error_ns
                <= 7
        );
        assert!(clock.tai_now().unwrap().from_network);
        clock.make_up(State::Lost, 0, 0);
        assert_eq!(clock.read(RawTime::from_ns(1)), (State::Lost, None));
        assert!(!clock.tai_now().unwrap().from_network);
    }

    #[test]
    fn frames_times_and_timestamps_lead_back_to_each_other() {
        for rate in [44_100, 48_000, 96_000, 192_000] {
            for frame in [0, 1, 47, 86_400_000_000_123, 345_600_000_000_001] {
                let time = media::time_of(frame, rate);
                assert_eq!(media::frame_at(time, rate), frame);
                let timestamp = media::rtp_timestamp(frame, 0xffff_0000);
                for near in [frame.saturating_sub(90_000), frame, frame + 90_000] {
                    let found = media::rtp_frame(timestamp, 0xffff_0000, near);
                    assert_eq!(found, Some(frame), "{rate} {frame} {near}");
                }
            }
        }
        assert_eq!(media::frame_at(1_000_000_000, 48_000), 48_000);
        assert_eq!(media::rtp_frame(u32::MAX, 0, 0), None);
    }
}
