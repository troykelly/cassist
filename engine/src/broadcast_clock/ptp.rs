//! Admission of trusted, simultaneous AES67 follower evidence. Not a servo,
//! peer protocol, device reader or assertion of hardware availability.

use super::{BroadcastClock, Domain, Epoch, Error as ClockError, Observation, Profile, Status};
use std::num::{NonZeroU32, NonZeroU64};

#[cfg(target_os = "linux")]
pub mod linux;
pub mod window;

/// Bind to a specific interface and PHC instance. The collector must rotate
/// generation on namespace, link, device, process or scheduler replacement,
/// even if both numeric indices are reused.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub ifindex: NonZeroU32,
    pub phc_index: u32,
    pub generation: NonZeroU64,
    pub domain: Domain,
}

#[derive(Clone, Copy)]
pub enum Servo {
    Acquiring,
    LockedFollower,
    Holdover,
    Fault,
}

/// No wire deserialization. A trusted local collector must latch one programme
/// boundary and the PHC in the same monotonic nanosecond domain used by poll.
/// All status and uncertainty fields must describe this very capture.
#[derive(Clone, Copy)]
pub struct Capture {
    pub epoch: Epoch,
    pub source: Source,
    pub servo: Servo,
    pub ptp_timescale: bool,
    pub time_traceable: bool,
    pub frequency_traceable: bool,
    pub hardware_timestamping: bool,
    pub before_ns: u64,
    pub after_ns: u64,
    pub frame: u64,
    pub phc_tai_ns: u64,
    /// Residual signed PHC offset from the selected master, not a correction.
    pub offset_ns: i64,
    /// Upper bounds including collector/servo and programme-latch error.
    pub clock_error_ns: NonZeroU64,
    pub latch_error_ns: NonZeroU64,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Error {
    Unsupported,
    SourceChanged,
    Unlocked,
    Untraceable,
    CaptureWindow,
    Uncertainty,
    Clock(ClockError),
}

/// One binding per clock epoch. All control and media calls must share the
/// same serialized owner. Drop is not a loss notification; call `lost` first.
#[must_use]
pub struct Admission {
    source: Source,
    epoch: Epoch,
    armed_at: u64,
}

impl Admission {
    /// Explicit new admission only. Suspend and withdraw the old route before
    /// negotiating a replacement. No fallback to system time or another PHC.
    pub fn arm(clock: &mut BroadcastClock, source: Source, now_ns: u64) -> Result<Self, Error> {
        let domain = source.domain;
        if domain.profile != Profile::Aes67Ptp
            || domain.number > 127
            || domain.grandmaster == [0; 8]
            || domain.grandmaster == [255; 8]
            || clock.config.sample_rate.get() != 48_000
            || source.phc_index > i32::MAX as u32
        {
            return Err(Error::Unsupported);
        }
        let epoch = clock
            .arm_binding(domain, now_ns, true)
            .map_err(Error::Clock)?;
        Ok(Self {
            source,
            epoch,
            armed_at: now_ns,
        })
    }

    pub fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// Call immediately on loss, step, missed collector events or teardown.
    /// An old notification cannot suspend a newer epoch.
    pub fn lost(&self, clock: &mut BroadcastClock, now_ns: u64) -> Result<(), Error> {
        clock.suspend(self.epoch, now_ns).map_err(Error::Clock)
    }

    pub fn submit(
        &self,
        clock: &mut BroadcastClock,
        now_ns: u64,
        capture: Capture,
    ) -> Result<Status, Error> {
        if capture.epoch != self.epoch {
            return Err(Error::Clock(ClockError::StaleEpoch));
        }
        clock.check_epoch(self.epoch).map_err(Error::Clock)?;
        let observation = match self.correlation(capture, now_ns, clock.config.max_age_ns.get()) {
            Ok(sample) => sample,
            Err(reason) => {
                self.lost(clock, now_ns)?;
                return Err(reason);
            }
        };
        // Excess uncertainty is also a loss event on duplicate captures;
        // the clock normally ignores reordered observations before this test.
        if i128::from(observation.error_ns) > clock.phase_allowance {
            self.lost(clock, now_ns)?;
            return Err(Error::Uncertainty);
        }
        clock
            .observe_binding(now_ns, observation, true)
            .map_err(Error::Clock)
    }

    fn correlation(&self, sample: Capture, now: u64, max_age: u64) -> Result<Observation, Error> {
        if sample.source != self.source {
            return Err(Error::SourceChanged);
        }
        if !matches!(sample.servo, Servo::LockedFollower) || !sample.hardware_timestamping {
            return Err(Error::Unlocked);
        }
        if !sample.ptp_timescale || !sample.time_traceable || !sample.frequency_traceable {
            return Err(Error::Untraceable);
        }
        if sample.before_ns < self.armed_at
            || sample.after_ns < sample.before_ns
            || sample.after_ns > now
            || now - sample.before_ns > max_age
            || sample.phc_tai_ns == 0
        {
            return Err(Error::CaptureWindow);
        }
        // Use the earlier edge for conservative expiry. Charge the entire
        // bracket, never subtract the observed offset to conceal a phase step.
        let error_ns = sample
            .offset_ns
            .unsigned_abs()
            .checked_add(sample.clock_error_ns.get())
            .and_then(|v| v.checked_add(sample.latch_error_ns.get()))
            .and_then(|v| v.checked_add(sample.after_ns - sample.before_ns))
            .ok_or(Error::Uncertainty)?;
        Ok(Observation {
            epoch: self.epoch,
            domain: self.source.domain,
            monotonic_ns: sample.before_ns,
            frame: sample.frame,
            network_ns: sample.phc_tai_ns,
            error_ns,
            locked: true,
            traceable: true,
        })
    }
}
