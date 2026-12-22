//! What a connection shows of the player, and the one watch it can have.
//!
//! Nothing here polls: the player wakes the watch, and the only timers are the
//! limits for the acknowledgement and for one event per second.

use super::flight::Work;
use crate::{lan::ControllerId, lan_service::ws::MAX_SOCKETS};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};
use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::time::{self, Instant};

#[cfg(test)]
mod tests;

/// A connection with a watch may be silent for days, and every other one closes
/// after a minute of silence. So one place is never taken for long, and somebody
/// new can always connect soon, for example to send a `stop`.
const MAX_WATCHES: usize = MAX_SOCKETS - 1;
// The limit of the contract for one engine.
const _: () = assert!(MAX_WATCHES <= 64);
const MAX_PER_CONTROLLER: usize = 4;
const EVENT_INTERVAL: Duration = Duration::from_secs(1);
const MAX_AGE_MS: u128 = 5_000;

/// The state of the player, all from one step. It has no `Debug`, because titles
/// must not reach a log.
pub(in crate::lan_service) struct Snapshot {
    /// Not later than the moment at which the position was true.
    pub(in crate::lan_service) sampled_at: std::time::Instant,
    pub(in crate::lan_service) position_ms: u64,
    pub(in crate::lan_service) event: Event,
}

/// Everything whose change is an event, so not the position and its age.
#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
pub(in crate::lan_service) struct Event {
    pub(in crate::lan_service) state: &'static str,
    pub(in crate::lan_service) track: Option<Track>,
    pub(in crate::lan_service) queue: Option<Queue>,
    pub(in crate::lan_service) skipped: Option<Skipped>,
    pub(in crate::lan_service) error: Option<&'static str>,
    /// Rises when the position differs from what a client would estimate. A
    /// client sees only the new position.
    pub(in crate::lan_service) jumps: u64,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
pub(in crate::lan_service) struct Track {
    pub(in crate::lan_service) instance: u64,
    pub(in crate::lan_service) title: String,
    pub(in crate::lan_service) duration_ms: Option<u64>,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
pub(in crate::lan_service) struct Queue {
    pub(in crate::lan_service) position: usize,
    pub(in crate::lan_service) length: usize,
    pub(in crate::lan_service) truncated: bool,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
pub(in crate::lan_service) struct Skipped {
    pub(in crate::lan_service) count: usize,
    pub(in crate::lan_service) last_title: String,
    pub(in crate::lan_service) last_error: &'static str,
}

impl Snapshot {
    /// For the wire. `None` if the sample is too old by `now`.
    pub(in crate::lan_service) fn json(
        &self,
        control_allowed: bool,
        now: std::time::Instant,
    ) -> Option<Value> {
        let age = now.saturating_duration_since(self.sampled_at);
        // Rounded up, because it must never be less than the true age.
        let age = age.as_nanos().div_ceil(1_000_000);
        if age > MAX_AGE_MS {
            return None;
        }
        let Event {
            state,
            track,
            queue,
            skipped,
            error,
            jumps: _,
        } = &self.event;
        Some(json!({
            "state": state,
            "controlAllowed": control_allowed,
            "track": track.as_ref().map(|track| json!({
                "trackInstance": track.instance,
                "title": track.title,
                "positionMs": self.position_ms,
                "sampleAgeMs": age as u64,
                "durationMs": track.duration_ms,
            })),
            "queue": queue.as_ref().map(|queue| json!({
                "position": queue.position,
                "length": queue.length,
                "truncated": queue.truncated,
            })),
            "skipped": skipped.as_ref().map(|skipped| json!({
                "count": skipped.count,
                "lastTitle": skipped.last_title,
                "lastError": skipped.last_error,
            })),
            "error": error,
        }))
    }
}

/// Tells that a snapshot taken now may differ from an earlier one.
pub(in crate::lan_service) trait Changes: Send {
    /// Ends after a change since this was made or last ended. `false` once the
    /// player is gone. The future can be dropped without losing a change.
    fn wait(&mut self) -> Work<'_, bool>;
}

/// The open player watches of the engine. The count of the session watches is in
/// the sessions, which an engine with a player need not have. No controller has
/// both kinds, since the player right excludes all others.
#[derive(Default)]
pub(in crate::lan_service) struct Watches(Mutex<Vec<ControllerId>>);

impl Watches {
    /// Locked alone, and only for a moment.
    fn lock(&self) -> MutexGuard<'_, Vec<ControllerId>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` if the controller or the engine has too many.
    pub(in crate::lan_service) fn open(&self, controller: ControllerId) -> Option<Place<'_>> {
        let mut open = self.lock();
        let own = open.iter().filter(|id| **id == controller).count();
        if own >= MAX_PER_CONTROLLER || open.len() >= MAX_WATCHES {
            return None;
        }
        open.push(controller);
        Some(Place {
            watches: self,
            controller,
        })
    }
}

/// Counts as one watch until it is dropped.
#[must_use]
pub(in crate::lan_service) struct Place<'a> {
    watches: &'a Watches,
    controller: ControllerId,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut open = self.watches.lock();
        if let Some(at) = open.iter().position(|id| *id == self.controller) {
            open.swap_remove(at);
        }
    }
}

/// What a client was last shown: the event, and whether it may command.
pub(in crate::lan_service) type Shown = (Event, bool);

pub(in crate::lan_service) struct Watch<'a> {
    pub(in crate::lan_service) id: [u8; 16],
    changes: Box<dyn Changes>,
    pub(in crate::lan_service) shown: Shown,
    pub(in crate::lan_service) sequence: u32,
    /// Until when the last message must be acknowledged. `None` if it is.
    pub(in crate::lan_service) due: Option<Instant>,
    released: Instant,
    /// There was a change since the last snapshot. Kept here, because `ready` can
    /// be dropped after it has seen the change.
    changed: bool,
    /// The player is gone. It does not come back.
    pub(in crate::lan_service) gone: bool,
    _place: Place<'a>,
}

impl<'a> Watch<'a> {
    /// `changes` must be older than the snapshot of `shown`.
    pub(in crate::lan_service) fn new(
        id: [u8; 16],
        changes: Box<dyn Changes>,
        shown: Shown,
        place: Place<'a>,
    ) -> Self {
        Self {
            id,
            changes,
            shown,
            sequence: 0,
            due: None,
            released: Instant::now(),
            changed: false,
            gone: false,
            _place: place,
        }
    }

    pub(in crate::lan_service) fn wire_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.id)
    }

    pub(in crate::lan_service) fn end(&self, code: &'static str) -> String {
        json!({"type":"watchEnd","watchId":self.wire_id(),"code":code}).to_string()
    }

    /// The message with the current `shown` and `sequence` was written.
    pub(in crate::lan_service) fn release(&mut self, limit: Duration) {
        self.released = Instant::now();
        self.due = Some(self.released + limit);
    }

    /// Call this right before the snapshot, so that no later change is missed.
    pub(in crate::lan_service) fn look(&mut self) {
        self.changed = false;
    }

    /// Ends when a new snapshot may be sent, or at once when the player is gone.
    /// That needs no acknowledgement, and is seen while one is missing. Can be
    /// dropped at any time.
    pub(in crate::lan_service) async fn ready(&mut self) {
        while !self.gone {
            let may_send = self.changed && self.due.is_none();
            let at = self.released + EVENT_INTERVAL;
            tokio::select! {
                biased;
                () = time::sleep_until(at), if may_send => return,
                open = self.changes.wait() => {
                    self.changed = true;
                    self.gone = !open;
                }
            }
        }
    }
}
