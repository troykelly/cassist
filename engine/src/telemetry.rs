//! Local consent and one-shot diagnostic aggregation, outside the render path.

const VERSION: u8 = 1;
const SATURATION: u8 = 16;

/// Only fixed engine fault categories. No caller-supplied fields or counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Diagnostic {
    RenderUnderrun,
    SchedulerReset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushOutcome {
    Idle,
    Accepted,
    Dropped,
}

/// Process-local preferences, independent and off on every new instance.
/// Registration here does not establish a connection or confer any rights.
/// Keep one instance with the local policy owner, not one per producer.
#[derive(Default)]
pub struct TelemetryPolicy {
    registration_opted_in: bool,
    telemetry_opted_in: bool,
    pending: [u8; 2],
}

impl TelemetryPolicy {
    pub fn registration_opted_in(&self) -> bool {
        self.registration_opted_in
    }

    pub fn set_registration_opt_in(&mut self, opted_in: bool) {
        self.registration_opted_in = opted_in;
    }

    pub fn telemetry_opted_in(&self) -> bool {
        self.telemetry_opted_in
    }

    pub fn set_telemetry_opt_in(&mut self, opted_in: bool) {
        self.telemetry_opted_in = opted_in;
        if !opted_in {
            self.pending = [0; 2];
        }
    }

    /// Record a local fault only with current telemetry consent.
    ///
    /// ```compile_fail
    /// use cassist_engine::telemetry::TelemetryPolicy;
    /// TelemetryPolicy::default().record(b"synthetic device ID or media bytes");
    /// ```
    pub fn record(&mut self, diagnostic: Diagnostic) {
        if !self.telemetry_opted_in {
            return;
        }
        let count = &mut self.pending[match diagnostic {
            Diagnostic::RenderUnderrun => 0,
            Diagnostic::SchedulerReset => 1,
        }];
        *count = (*count + 1).min(SATURATION);
    }

    /// Offer one fixed-width report synchronously, only while consent is on.
    /// The sink must not queue, persist, retry, or start deferred sends. Its
    /// return value says only whether it accepted this one attempt. A report
    /// already accepted cannot be recalled. Serialize all calls with the local
    /// consent owner; do not call a potentially blocking sink on a render thread.
    pub fn flush(&mut self, sink: impl FnOnce(&[u8; 3]) -> bool) -> FlushOutcome {
        if !self.telemetry_opted_in || self.pending == [0; 2] {
            return FlushOutcome::Idle;
        }
        let [underruns, resets] = std::mem::take(&mut self.pending);
        if sink(&[VERSION, bucket(underruns), bucket(resets)]) {
            FlushOutcome::Accepted
        } else {
            FlushOutcome::Dropped
        }
    }
}

fn bucket(count: u8) -> u8 {
    match count {
        0 => 0,
        1..=3 => 1,
        4..=15 => 2,
        _ => 3,
    }
}
