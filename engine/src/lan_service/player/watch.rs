//! What a connection shows of the player, and the one watch it can have.
//!
//! Nothing here polls: the player wakes the watch, and the only timers are the
//! limits for the acknowledgement and for one event per second.

use super::{flight::Work, Entry};
use crate::{lan::ControllerId, lan_service::ws::MAX_SOCKETS};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::time::{self, Instant};

#[cfg(test)]
mod tests;

/// A connection with a watch of any kind may be silent for days, and every other one
/// closes after a minute of silence. So one place is never taken for long, and
/// somebody new can always connect soon, for example to send a `stop`.
const MAX_WATCHING: usize = MAX_SOCKETS - 1;
const MAX_PER_CONTROLLER: usize = 4;
/// So that a client can end its watch and start a new one, also after a lost
/// connection, before somebody else takes the seat.
const KEEP_SEAT: Duration = Duration::from_secs(5);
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
    /// From 0 to 100. `None` for a client that did not negotiate it.
    pub(in crate::lan_service) volume: Option<u8>,
    /// `None` for a client that did not negotiate it.
    pub(in crate::lan_service) modes: Option<Modes>,
    /// `None` if the file says nothing, and for a client that did not negotiate it.
    pub(in crate::lan_service) tags: Option<Tags>,
    /// Rises when the position differs from what a client would estimate. A
    /// client sees only the new position.
    pub(in crate::lan_service) jumps: u64,
    /// Only for clients that negotiated it.
    pub(in crate::lan_service) preparing: Option<Preparing>,
}

/// What is copied first, and then starts by itself.
#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
pub(in crate::lan_service) struct Preparing {
    pub(in crate::lan_service) entry: Arc<Entry>,
    pub(in crate::lan_service) state: &'static str,
    pub(in crate::lan_service) percent: Option<u8>,
    pub(in crate::lan_service) error: Option<&'static str>,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
pub(in crate::lan_service) struct Track {
    pub(in crate::lan_service) instance: u64,
    pub(in crate::lan_service) title: String,
    pub(in crate::lan_service) duration_ms: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::lan_service) struct Modes {
    pub(in crate::lan_service) repeat: &'static str,
    pub(in crate::lan_service) shuffle: bool,
    pub(in crate::lan_service) applies: bool,
}

/// What the file says about itself. At least one of them is there.
#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
pub(in crate::lan_service) struct Tags {
    pub(in crate::lan_service) title: Option<String>,
    pub(in crate::lan_service) artist: Option<String>,
    pub(in crate::lan_service) album: Option<String>,
}

impl Tags {
    pub(in crate::lan_service) fn json(&self) -> Value {
        json!({"title": self.title, "artist": self.artist, "album": self.album})
    }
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
            volume,
            modes,
            tags: _,
            jumps: _,
            preparing: _,
        } = &self.event;
        let mut json = json!({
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
        });
        if let Some(volume) = volume {
            json["volume"] = (*volume).into();
        }
        if let Some(modes) = modes {
            json["modes"] = json!({
                "repeat": modes.repeat,
                "shuffle": modes.shuffle,
                "applies": modes.applies,
            });
        }
        Some(json)
    }
}

/// Tells that a snapshot taken now may differ from an earlier one.
pub(in crate::lan_service) trait Changes: Send {
    /// Ends after a change since this was made or last ended. `false` once the
    /// player is gone. The future can be dropped without losing a change.
    fn wait(&mut self) -> Work<'_, bool>;
}

/// The connections of the engine that have a watch, of the player or of sessions. A
/// controller has one connection, so each seat belongs to one controller.
#[derive(Default)]
pub(in crate::lan_service) struct Watches(Mutex<Vec<Seat>>);

struct Seat {
    controller: ControllerId,
    revision: u64,
    /// The open watches of this connection.
    watches: usize,
    /// Until when the seat is kept without a watch.
    until: Option<Instant>,
    /// The binding has ended, so nothing is kept for it.
    ended: bool,
}

impl Watches {
    /// May be called with the authority locked. Nothing else is locked under it.
    fn lock(&self) -> MutexGuard<'_, Vec<Seat>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` if the controller has too many watches, or too many connections have
    /// one. A further watch of the same connection needs no other seat.
    pub(in crate::lan_service) fn open(
        self: &Arc<Self>,
        controller: ControllerId,
        revision: u64,
    ) -> Option<Place> {
        let now = Instant::now();
        let mut seats = self.lock();
        seats.retain(|seat| seat.watches > 0 || seat.until.is_some_and(|until| now < until));
        let own = seats
            .iter()
            .position(|seat| (seat.controller, seat.revision) == (controller, revision));
        let at = match own {
            Some(at) if seats[at].watches >= MAX_PER_CONTROLLER => return None,
            Some(at) => at,
            None if seats.len() >= MAX_WATCHING => return None,
            None => {
                seats.push(Seat {
                    controller,
                    revision,
                    watches: 0,
                    until: None,
                    ended: false,
                });
                seats.len() - 1
            }
        };
        seats[at].watches += 1;
        drop(seats);
        Some(Place {
            watches: Arc::clone(self),
            controller,
            revision,
            started: false,
        })
    }

    /// Nothing is kept for a binding that has ended.
    pub(in crate::lan_service) fn end(&self, mut ended: impl FnMut(ControllerId, u64) -> bool) {
        self.lock().retain_mut(|seat| {
            seat.ended |= ended(seat.controller, seat.revision);
            seat.watches > 0 || !seat.ended
        });
    }
}

/// Counts as one watch until it is dropped.
#[must_use]
pub(in crate::lan_service) struct Place {
    watches: Arc<Watches>,
    controller: ControllerId,
    revision: u64,
    started: bool,
}

impl Place {
    /// The first snapshot was written. Without that, no seat is kept.
    pub(in crate::lan_service) fn start(&mut self) {
        self.started = true;
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut seats = self.watches.lock();
        let own = (self.controller, self.revision);
        let found = seats
            .iter()
            .position(|seat| (seat.controller, seat.revision) == own);
        let Some(at) = found else { return };
        let now = Instant::now();
        let seat = &mut seats[at];
        seat.watches -= 1;
        if self.started {
            seat.until = Some(now + KEEP_SEAT);
        }
        let kept = !seat.ended && seat.until.is_some_and(|until| now < until);
        if seat.watches == 0 && !kept {
            seats.swap_remove(at);
        }
    }
}

/// What a client was last shown: the event, and whether it may command.
pub(in crate::lan_service) type Shown = (Event, bool);

pub(in crate::lan_service) struct Watch {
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
    place: Place,
}

impl Watch {
    /// `changes` must be older than the snapshot of `shown`.
    pub(in crate::lan_service) fn new(
        id: [u8; 16],
        changes: Box<dyn Changes>,
        shown: Shown,
        place: Place,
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
            place,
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
        self.place.start();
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
