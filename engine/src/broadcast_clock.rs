//! Admission and shared RX/TX timestamp conversion for one programme.
//!
//! This is not a clock servo. A trusted backend must correlate the external
//! clock, monotonic clock and programme frame, and report loss and clock steps.

use std::num::{NonZeroU32, NonZeroU64};

pub mod ptp;

const BILLION: i128 = 1_000_000_000;

/// Keep profile-specific negotiation in the adapter; equal domain numbers do
/// not imply compatibility. No profile here implies hardware support.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Aes67Ptp,
    RavennaPtp,
    SmpteSt2059,
    Gptp8021As,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Domain {
    pub profile: Profile,
    pub number: u8,
    pub grandmaster: [u8; 8],
    /// Backend time-base generation, including steps without a GM change.
    pub time_base: u64,
}

/// Process-local qualification and programme identity, not an on-wire field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Epoch(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Config {
    pub sample_rate: NonZeroU32,
    /// Maximum observation age; after this deadline there is no holdover.
    pub max_age_ns: NonZeroU64,
    /// Minimum interval between accepted correlations.
    pub min_spacing_ns: NonZeroU64,
    /// Look-back/look-ahead around the latest accepted correlation.
    pub horizon_frames: NonZeroU32,
    /// Total phase-error budget, including extrapolation and measurement error.
    pub max_error_ns: NonZeroU64,
    /// Allowed rate error for each of external/monotonic and programme/monotonic.
    pub max_rate_error_ppb: u32,
}

/// A trusted, simultaneous backend correlation (not peer-supplied claims).
/// `error_ns` bounds the uncertainty of the captured correlation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Observation {
    pub epoch: Epoch,
    pub domain: Domain,
    pub monotonic_ns: u64,
    pub frame: u64,
    pub network_ns: u64,
    pub error_ns: u64,
    pub locked: bool,
    pub traceable: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Config,
    IdentityExhausted,
    StaleEpoch,
    ForeignDomain,
    Unqualified,
    Expired,
    Monotonic,
    StaleObservation,
    Step,
    OutOfWindow,
    Overflow,
    AmbiguousRtp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Idle,
    Acquiring,
    Qualified,
    Suspended(Error),
}

/// Adapter-provided RTP phase binding for a negotiated stream. The RTP tick
/// rate must equal the programme frame rate. Use a current reference, never
/// a value inferred solely from packet arrival or an unqualified sender.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RtpReference {
    pub epoch: Epoch,
    pub frame: u64,
    pub timestamp: u32,
}

struct Binding {
    epoch: Epoch,
    ptp_only: bool,
    domain: Domain,
    armed_at: u64,
    anchor: Option<Observation>,
    latest: Option<Observation>,
}

/// Serialized, allocation-free correlation and conversion. Pass values from
/// the same trusted, nondecreasing monotonic source to every call.
pub struct BroadcastClock {
    config: Config,
    phase_allowance: i128,
    status: Status,
    binding: Option<Binding>,
    now: u64,
    last_frame: u64,
}

impl BroadcastClock {
    pub fn new(config: Config) -> Result<Self, Error> {
        if config.min_spacing_ns > config.max_age_ns
            || config.horizon_frames.get() >= (1 << 30)
            || config.max_rate_error_ppb > 1_000_000
            || config.sample_rate.get() > 1_000_000_000
            || config.max_age_ns.get() > 60_000_000_000
        {
            return Err(Error::Config);
        }
        // Each of the two monotonic comparisons can contribute to relative
        // network/programme drift. Reserve both margins over the requested
        // window and observation age, rounding conservatively upwards.
        let window = (u128::from(config.horizon_frames.get()) * 1_000_000_000)
            .div_ceil(u128::from(config.sample_rate.get()));
        // In a slow programme, a nominal window can take longer to elapse.
        let elapsed = (window * 1_000).div_ceil(999) + u128::from(config.max_age_ns.get());
        let drift = (elapsed * 2 * u128::from(config.max_rate_error_ppb)).div_ceil(1_000_000_000);
        // One ns for integer mapping quantization.
        let phase_allowance = i128::from(config.max_error_ns.get()) - drift as i128 - 1;
        if phase_allowance < 0 {
            return Err(Error::Config);
        }
        Ok(Self {
            config,
            phase_allowance,
            status: Status::Idle,
            binding: None,
            now: 0,
            last_frame: 0,
        })
    }

    /// Explicitly start a new epoch. Drop buffered/scheduled work from the
    /// previous epoch and re-preroll downstream before using the new mapping.
    pub fn arm(&mut self, domain: Domain, now_ns: u64) -> Result<Epoch, Error> {
        self.arm_binding(domain, now_ns, false)
    }

    fn arm_binding(&mut self, domain: Domain, now_ns: u64, ptp_only: bool) -> Result<Epoch, Error> {
        self.tick(now_ns)?;
        let epoch = Epoch(crate::identity().map_err(|_| Error::IdentityExhausted)?);
        self.binding = Some(Binding {
            epoch,
            ptp_only,
            domain,
            armed_at: now_ns,
            anchor: None,
            latest: None,
        });
        self.status = Status::Acquiring;
        Ok(epoch)
    }

    fn fail(&mut self, reason: Error) -> Error {
        self.status = Status::Suspended(reason);
        reason
    }

    fn tick(&mut self, now_ns: u64) -> Result<(), Error> {
        if now_ns < self.now {
            return Err(self.fail(Error::Monotonic));
        }
        self.now = now_ns;
        Ok(())
    }

    fn advance(&mut self, now_ns: u64) -> Result<(), Error> {
        self.tick(now_ns)?;
        if matches!(self.status, Status::Acquiring | Status::Qualified) {
            let binding = self.binding.as_ref().expect("active binding");
            let measured_at = binding
                .latest
                .map_or(binding.armed_at, |sample| sample.monotonic_ns);
            if now_ns - measured_at > self.config.max_age_ns.get() {
                return Err(self.fail(Error::Expired));
            }
        }
        Ok(())
    }

    fn check_epoch(&self, epoch: Epoch) -> Result<(), Error> {
        if self
            .binding
            .as_ref()
            .is_some_and(|binding| binding.epoch == epoch)
        {
            Ok(())
        } else {
            Err(Error::StaleEpoch)
        }
    }

    /// Immediate, explicit invalidation on an out-of-band backend lock-loss
    /// event. A delayed event from a previous epoch has no effect.
    pub fn suspend(&mut self, epoch: Epoch, now_ns: u64) -> Result<(), Error> {
        self.check_epoch(epoch)?;
        self.advance(now_ns)?;
        if !matches!(self.status, Status::Suspended(_)) {
            self.fail(Error::Unqualified);
        }
        Ok(())
    }

    /// Invalidate the exact binding when the owner cannot read monotonic time.
    /// Do not invent a timestamp or advance an unrelated epoch.
    pub(crate) fn monotonic_lost(&mut self, epoch: Epoch) -> Result<(), Error> {
        self.check_epoch(epoch)?;
        self.fail(Error::Monotonic);
        Ok(())
    }

    pub fn observe(&mut self, now_ns: u64, sample: Observation) -> Result<Status, Error> {
        self.observe_binding(now_ns, sample, false)
    }

    fn observe_binding(
        &mut self,
        now_ns: u64,
        sample: Observation,
        ptp: bool,
    ) -> Result<Status, Error> {
        self.check_epoch(sample.epoch)?;
        self.advance(now_ns)?;
        if matches!(self.status, Status::Suspended(_)) {
            return Err(Error::Unqualified);
        }
        let binding = self.binding.as_ref().expect("checked epoch");
        if binding.ptp_only != ptp {
            return Err(self.fail(Error::Unqualified));
        }
        if sample.monotonic_ns > now_ns {
            return Err(self.fail(Error::Monotonic));
        }
        if sample.monotonic_ns < binding.armed_at
            || now_ns - sample.monotonic_ns > self.config.max_age_ns.get()
            || binding
                .latest
                .is_some_and(|latest| sample.monotonic_ns <= latest.monotonic_ns)
        {
            return Err(Error::StaleObservation);
        }
        if binding.domain != sample.domain {
            return Err(self.fail(Error::ForeignDomain));
        }
        if !sample.locked || !sample.traceable || i128::from(sample.error_ns) > self.phase_allowance
        {
            return Err(self.fail(Error::Unqualified));
        }
        if sample.frame < self.last_frame {
            return Err(self.fail(Error::Step));
        }
        if let Some(latest) = binding.latest {
            let elapsed = sample.monotonic_ns - latest.monotonic_ns;
            if elapsed < self.config.min_spacing_ns.get() {
                // Do not refresh the observation deadline with closely spaced
                // positive samples. Invalidating events above are immediate.
                return Err(Error::StaleObservation);
            }
            let anchor = binding.anchor.expect("latest implies anchor");
            let frame_duration = (i128::from(sample.frame) - i128::from(latest.frame)) * BILLION;
            let ns_delta = i128::from(sample.network_ns) - i128::from(latest.network_ns);
            let elapsed = i128::from(elapsed);
            let rate = i128::from(self.config.max_rate_error_ppb);
            let hz = i128::from(self.config.sample_rate.get());
            let expected_network = i128::from(anchor.network_ns)
                + round_div(
                    (i128::from(sample.frame) - i128::from(anchor.frame)) * BILLION,
                    hz,
                );
            let phase_error = (i128::from(sample.network_ns) - expected_network).abs()
                + i128::from(anchor.error_ns)
                + i128::from(sample.error_ns);
            if sample.frame == latest.frame
                || ns_delta <= 0
                || (ns_delta - elapsed).abs() * BILLION > elapsed * rate
                || (frame_duration - elapsed * hz).abs() * BILLION > elapsed * hz * rate
                || phase_error > self.phase_allowance
            {
                return Err(self.fail(Error::Step));
            }
            self.status = Status::Qualified;
        }
        let binding = self.binding.as_mut().expect("checked epoch");
        binding.anchor.get_or_insert(sample);
        binding.latest = Some(sample);
        self.last_frame = sample.frame;
        Ok(self.status)
    }

    /// Polling also expires the qualification, even if no media is flowing.
    pub fn status(&mut self, now_ns: u64) -> Status {
        let _ = self.advance(now_ns);
        self.status
    }

    /// Exact first invalid nanosecond for the admitted observation, not a
    /// polling period. The selected collector and driver share this domain.
    pub(crate) fn observation_expiry(&self, epoch: Epoch) -> Option<u64> {
        self.check_epoch(epoch).ok()?;
        let at = self.binding.as_ref()?.latest?.monotonic_ns;
        at.checked_add(self.config.max_age_ns.get())?.checked_add(1)
    }

    fn qualified(&mut self, epoch: Epoch, now_ns: u64) -> Result<&Binding, Error> {
        self.check_epoch(epoch)?;
        self.advance(now_ns)?;
        if self.status == Status::Qualified {
            Ok(self.binding.as_ref().expect("qualified binding"))
        } else {
            Err(Error::Unqualified)
        }
    }

    /// Signalling adapters need the exact clock identity and a stable phase
    /// origin. Do not recompute RTP phase from a rounded ns value per frame.
    pub(crate) fn qualified_anchor(
        &mut self,
        epoch: Epoch,
        now_ns: u64,
        frame: Option<u64>,
    ) -> Result<(u32, Observation), Error> {
        let rate = self.config.sample_rate.get();
        let (_, horizon) = self.limits();
        let binding = self.qualified(epoch, now_ns)?;
        if let Some(frame) = frame {
            check_window(horizon, binding, frame)?;
        }
        Ok((rate, binding.anchor.expect("qualified anchor")))
    }

    /// TX presentation reference in the qualified network timescale. Device
    /// send lead/queue, network delay and actual sink playout are separate.
    pub fn network_time(&mut self, epoch: Epoch, now_ns: u64, frame: u64) -> Result<u64, Error> {
        let (hz, horizon) = self.limits();
        let binding = self.qualified(epoch, now_ns)?;
        check_window(horizon, binding, frame)?;
        let anchor = binding.anchor.expect("qualified anchor");
        let delta = (i128::from(frame) - i128::from(anchor.frame)) * BILLION;
        u64::try_from(i128::from(anchor.network_ns) + round_div(delta, hz))
            .map_err(|_| Error::Overflow)
    }

    /// RX placement on the same programme timeline, rounding to nearest frame.
    pub fn programme_frame(
        &mut self,
        epoch: Epoch,
        now_ns: u64,
        network_ns: u64,
    ) -> Result<u64, Error> {
        let (hz, horizon) = self.limits();
        let binding = self.qualified(epoch, now_ns)?;
        let anchor = binding.anchor.expect("qualified anchor");
        let delta = (i128::from(network_ns) - i128::from(anchor.network_ns)) * hz;
        let frame = u64::try_from(i128::from(anchor.frame) + round_div(delta, BILLION))
            .map_err(|_| Error::Overflow)?;
        check_window(horizon, binding, frame)?;
        Ok(frame)
    }

    pub fn rtp_timestamp(
        &mut self,
        reference: RtpReference,
        now_ns: u64,
        frame: u64,
    ) -> Result<u32, Error> {
        let (_, horizon) = self.limits();
        let binding = self.qualified(reference.epoch, now_ns)?;
        check_window(horizon, binding, reference.frame)?;
        check_window(horizon, binding, frame)?;
        Ok(reference
            .timestamp
            .wrapping_add(frame.wrapping_sub(reference.frame) as u32))
    }

    pub fn rtp_frame(
        &mut self,
        reference: RtpReference,
        now_ns: u64,
        timestamp: u32,
    ) -> Result<u64, Error> {
        let (_, horizon) = self.limits();
        let binding = self.qualified(reference.epoch, now_ns)?;
        check_window(horizon, binding, reference.frame)?;
        let delta = timestamp.wrapping_sub(reference.timestamp) as i32;
        if delta == i32::MIN {
            return Err(Error::AmbiguousRtp);
        }
        let frame = reference
            .frame
            .checked_add_signed(i64::from(delta))
            .ok_or(Error::Overflow)?;
        check_window(horizon, binding, frame)?;
        Ok(frame)
    }

    fn limits(&self) -> (i128, u64) {
        (
            i128::from(self.config.sample_rate.get()),
            u64::from(self.config.horizon_frames.get()),
        )
    }
}

fn check_window(horizon: u64, binding: &Binding, frame: u64) -> Result<(), Error> {
    if frame >= binding.anchor.expect("qualified anchor").frame
        && binding
            .latest
            .expect("qualified sample")
            .frame
            .abs_diff(frame)
            <= horizon
    {
        Ok(())
    } else {
        Err(Error::OutOfWindow)
    }
}

// Signed nearest integer, ties away from zero; operands here fit in i128.
fn round_div(numerator: i128, divisor: i128) -> i128 {
    (numerator + numerator.signum() * (divisor / 2)) / divisor
}
