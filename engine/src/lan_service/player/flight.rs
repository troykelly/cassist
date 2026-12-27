//! The requests in progress on one player connection, and what they may keep in
//! memory. Nothing here reads, writes, locks the authority or starts a task: the
//! socket loop polls it, so dropping the connection drops all of it.

use super::{
    orders::{Held, Orders, Slot},
    watch::{Changes, Snapshot},
    Entry, Identifier,
};
use serde::{Deserialize, Deserializer};
use std::{
    future::{poll_fn, Future},
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::time::Instant;

#[cfg(test)]
mod tests;

/// What must be left of the deadline when the player gets a command.
pub(in crate::lan_service) const HANDOVER_TIME: Duration = Duration::from_millis(500);
/// If the player has not answered this long before the deadline, the outcome is
/// unknown.
const ANSWER_TIME: Duration = Duration::from_millis(250);

const KIB: usize = 1024;
/// All payloads of one connection.
const BUDGET: usize = 512 * KIB;
/// The message being read, in the codec and as text, and the codec's buffer for
/// the message being written.
const TRANSPORT: usize = (8 + 8 + 69) * KIB;
/// The one reply that is being made, with the entries of its page.
const REPLY: usize = 78 * KIB;
/// A command and its reply.
const COMMAND: usize = 5 * KIB;
/// A `stop` reserves nothing, because room for two is always kept.
const STOPS: usize = 2 * COMMAND;
/// The most that one list of a folder may keep, from the call that makes it to
/// its last page.
pub(in crate::lan_service) const LIST: usize = 320 * KIB;
/// What the player watch keeps to compare: two titles and small fields. Its
/// messages are far smaller than `REPLY`, and only one of all is made at a time.
const WATCH: usize = 2 * KIB;
/// Any other request of a player controller, which can read nothing large.
const OTHER: usize = 5 * KIB;
/// A base request of any other controller. It has no list.
const BASE: usize = 73 * KIB;
const FREE: usize = BUDGET - TRANSPORT - REPLY - STOPS - WATCH;
// One request in each place always fits, and a `play` that storage still has.
const _: () = assert!(LIST + 2 * COMMAND + OTHER <= FREE && BASE <= FREE);

pub(in crate::lan_service) type Work<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// The error is the code of a base error.
pub(in crate::lan_service) type Browsing = Work<'static, Result<Box<dyn Listing>, &'static str>>;
pub(in crate::lan_service) type Preparing = Work<'static, Result<Box<dyn Prepared>, Refusal>>;
pub(in crate::lan_service) type Answer = Work<'static, Outcome>;
/// Whether the player took a command. A refusal gives the call back.
pub(in crate::lan_service) type Handover = Result<Answer, (NotTaken, Call)>;

/// The player, as the socket needs it: a thin layer over its facade. No method
/// may wait, nor call the service.
///
/// A `Call` must be kept until the work has really ended, also if the returned
/// future is dropped before. Drop it before giving the result, or the client's
/// next request can be refused. Work that can hang needs a thread of the player,
/// never one of the local service.
pub(in crate::lan_service) trait Player: Send + Sync {
    /// The folder that holds the whole library.
    fn root(&self) -> Entry;
    /// Reads one folder, once.
    fn browse(&self, folder: &Entry, call: Call) -> Browsing;
    /// Opens what a `play` needs. Nothing plays until it is handed over.
    /// With `waits`, something that must be copied first is no refusal: it then starts
    /// by itself later.
    fn prepare(&self, entry: &Entry, call: Call, waits: bool) -> Preparing;
    /// Queues a command at once, or refuses it at once. The authority is locked.
    fn hand_over(&self, command: Control, call: Call) -> Handover;
    /// `None` once the player is gone. The authority is locked.
    fn snapshot(&self) -> Option<Snapshot>;
    /// Make this before the first snapshot. `None` once the player is gone.
    fn changes(&self) -> Option<Box<dyn Changes>>;
}

/// One reading of a folder. It never changes, so its pages are stable. Nothing
/// here reads storage.
pub(in crate::lan_service) trait Listing: Send {
    fn folder(&self) -> Entry;
    fn len(&self) -> usize;
    fn page(&self, first: usize, count: usize) -> Vec<Entry>;
    fn truncated(&self) -> bool;
    fn held_bytes(&self) -> usize;
}

/// Something open that can be played. It may keep the `Call` of `prepare`.
pub(in crate::lan_service) trait Prepared: Send {
    /// Like `Player::hand_over`. Also gives back what `prepare` kept, so that
    /// nothing is dropped while the authority is locked.
    fn play(self: Box<Self>, call: Call) -> (Handover, Option<Call>);
}

/// The command never runs.
#[derive(Clone, Copy)]
pub(in crate::lan_service) enum NotTaken {
    /// The queue is full. Never for a `stop`.
    Full,
    /// The player has ended.
    Gone,
}

impl NotTaken {
    pub(in crate::lan_service) fn code(self) -> &'static str {
        match self {
            Self::Full => "rate_limited",
            Self::Gone => "unavailable",
        }
    }
}

pub(in crate::lan_service) enum Refusal {
    /// A reason of the contract. The command had no effect.
    Rejected(&'static str),
    /// The code of a base error.
    Error(&'static str),
}

pub(in crate::lan_service) enum Outcome {
    Accepted,
    Rejected(&'static str),
    Unknown,
}

/// One call to storage or to the player. See `Player`.
#[must_use]
pub(in crate::lan_service) struct Call {
    _held: Held,
    /// What the call may keep, also when nobody waits for it any more.
    _memory: Option<Arc<Reservation>>,
}

impl From<Held> for Call {
    fn from(held: Held) -> Self {
        Self {
            _held: held,
            _memory: None,
        }
    }
}

/// How a folder repeats.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
#[serde(rename_all = "lowercase")]
pub(in crate::lan_service) enum Repeat {
    Off,
    All,
    One,
}

/// Every command but `play`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(in crate::lan_service) enum Control {
    Pause,
    Resume,
    Next,
    Previous,
    Stop,
    /// Ends the waiting for a copy, and nothing else.
    CancelPreparing,
    Seek {
        position_ms: u64,
        instance: u64,
    },
    /// From 0 to 100.
    Volume(u8),
    Repeat(Repeat),
    Shuffle(bool),
}

/// A negotiated `localplayer` request with a valid body.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(in crate::lan_service) enum Operation {
    Watch,
    /// The root without an identifier.
    Browse(Option<Identifier>),
    /// The folder, and where its listing continues.
    Page(Identifier, Identifier),
    Play(Identifier),
    Control(Control),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoBody {}

/// Absent is fine, and null is not.
fn present<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Identifier>, D::Error> {
    Identifier::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowseBody {
    #[serde(default, deserialize_with = "present")]
    id: Option<Identifier>,
    #[serde(default, deserialize_with = "present")]
    cursor: Option<Identifier>,
}

// Braces, because serde lets a unit variant have any other field.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum CommandBody {
    Play {
        id: Identifier,
    },
    Pause {},
    Resume {},
    Next {},
    Previous {},
    Stop {},
    #[serde(rename = "cancelPreparing")]
    CancelPreparing {},
    Seek {
        #[serde(rename = "positionMs")]
        position_ms: u64,
        #[serde(rename = "trackInstance")]
        instance: u64,
    },
    Volume {
        percent: u8,
    },
    Repeat {
        mode: Repeat,
    },
    Shuffle {
        on: bool,
    },
}

impl Operation {
    pub(in crate::lan_service) fn parse(op: &str, body: &str) -> Option<Self> {
        const WEEK_MS: u64 = 7 * 24 * 60 * 60 * 1000;
        const MAX_SAFE: u64 = (1 << 53) - 1;
        match op {
            "localplayer.watch" => {
                let NoBody {} = serde_json::from_str(body).ok()?;
                Some(Self::Watch)
            }
            "localplayer.browse" => {
                let BrowseBody { id, cursor } = serde_json::from_str(body).ok()?;
                match (id, cursor) {
                    (Some(id), Some(cursor)) => Some(Self::Page(id, cursor)),
                    (None, Some(_)) => None,
                    (id, None) => Some(Self::Browse(id)),
                }
            }
            "localplayer.command" => {
                let control = match serde_json::from_str(body).ok()? {
                    CommandBody::Play { id } => return Some(Self::Play(id)),
                    CommandBody::Pause {} => Control::Pause,
                    CommandBody::Resume {} => Control::Resume,
                    CommandBody::Next {} => Control::Next,
                    CommandBody::Previous {} => Control::Previous,
                    CommandBody::Stop {} => Control::Stop,
                    CommandBody::CancelPreparing {} => Control::CancelPreparing,
                    CommandBody::Seek {
                        position_ms,
                        instance,
                    } => {
                        if position_ms > WEEK_MS || !(1..=MAX_SAFE).contains(&instance) {
                            return None;
                        }
                        Control::Seek {
                            position_ms,
                            instance,
                        }
                    }
                    CommandBody::Volume { percent } if percent <= 100 => Control::Volume(percent),
                    CommandBody::Volume { .. } => return None,
                    CommandBody::Repeat { mode } => Control::Repeat(mode),
                    CommandBody::Shuffle { on } => Control::Shuffle(on),
                };
                Some(Self::Control(control))
            }
            _ => None,
        }
    }
}

/// Counts what requests and abandoned calls of one connection may keep.
#[derive(Clone, Default)]
struct Budget(Arc<AtomicUsize>);

impl Budget {
    /// Only the socket loop reserves. Calls on other threads can only give back,
    /// so the sum cannot rise between the check and the addition.
    fn reserve(&self, bytes: usize) -> Option<Arc<Reservation>> {
        if self.0.load(Ordering::Relaxed) + bytes > FREE {
            return None;
        }
        self.0.fetch_add(bytes, Ordering::Relaxed);
        Some(Arc::new(Reservation {
            budget: self.clone(),
            bytes,
        }))
    }
}

#[must_use]
pub(in crate::lan_service) struct Reservation {
    budget: Budget,
    bytes: usize,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Where a request is while it is in progress. Nothing else may take the place
/// for a `stop`.
#[derive(Clone, Copy)]
pub(in crate::lan_service) enum Place {
    Browse,
    Command,
    Stop,
    Other,
}

pub(in crate::lan_service) enum Stage<'a, B> {
    /// An operation of the base protocol.
    Base(Work<'a, B>),
    Browsing(Browsing),
    /// A `play` that waits for storage.
    Preparing(Preparing),
    /// A `stop` that waits until the player has answered an earlier one.
    Waiting,
    /// The player has it. Nothing can undo that.
    Handed(Answer),
}

pub(in crate::lan_service) struct Job<'a, B> {
    pub(in crate::lan_service) id: u32,
    pub(in crate::lan_service) deadline: Instant,
    /// The order among all requests of the controller. Zero if it has none.
    pub(in crate::lan_service) number: u64,
    pub(in crate::lan_service) stage: Stage<'a, B>,
    /// Kept as long as the request, and shared with its call to storage.
    pub(in crate::lan_service) _memory: Option<Arc<Reservation>>,
}

impl<B> Job<'_, B> {
    /// When the request ends without a result. A command is admitted only with
    /// `HANDOVER_TIME` left, so this is not before its start.
    fn due(&self) -> Instant {
        match self.stage {
            Stage::Base(_) | Stage::Browsing(_) => self.deadline,
            Stage::Preparing(_) | Stage::Waiting => self.deadline - HANDOVER_TIME,
            Stage::Handed(_) => self.deadline - ANSWER_TIME,
        }
    }

    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Done<B>> {
        match &mut self.stage {
            Stage::Base(work) => work.as_mut().poll(cx).map(Done::Base),
            Stage::Browsing(work) => work.as_mut().poll(cx).map(Done::Listed),
            Stage::Preparing(work) => work.as_mut().poll(cx).map(Done::Prepared),
            Stage::Handed(work) => work.as_mut().poll(cx).map(Done::Answered),
            Stage::Waiting => Poll::Pending,
        }
    }
}

/// How a stage ended.
pub(in crate::lan_service) enum Done<B> {
    Base(B),
    Listed(Result<Box<dyn Listing>, &'static str>),
    Prepared(Result<Box<dyn Prepared>, Refusal>),
    Answered(Outcome),
}

/// `B` is what a base operation gives.
pub(in crate::lan_service) struct Flight<'a, B> {
    orders: Arc<Orders>,
    budget: Budget,
    jobs: [Option<Job<'a, B>>; 4],
}

impl<'a, B> Flight<'a, B> {
    pub(in crate::lan_service) fn new(orders: Arc<Orders>) -> Self {
        Self {
            orders,
            budget: Budget::default(),
            jobs: [None, None, None, None],
        }
    }

    pub(in crate::lan_service) fn orders(&self) -> &Arc<Orders> {
        &self.orders
    }

    pub(in crate::lan_service) fn is_free(&self, place: Place) -> bool {
        self.jobs[place as usize].is_none()
    }

    /// A second `stop` may take the place for other requests.
    pub(in crate::lan_service) fn place_for_stop(&self) -> Option<Place> {
        [Place::Stop, Place::Other]
            .into_iter()
            .find(|&place| self.is_free(place))
    }

    /// Room for a base request. `None` also if its place is taken.
    pub(in crate::lan_service) fn admit_base(&self, only_player: bool) -> Option<Arc<Reservation>> {
        if !self.is_free(Place::Other) {
            return None;
        }
        self.budget.reserve(if only_player { OTHER } else { BASE })
    }

    /// Whether a browse has to be refused, because storage still has an earlier
    /// one, even of an earlier connection.
    pub(in crate::lan_service) fn browse_waits(&self) -> bool {
        !self.is_free(Place::Browse) || self.orders.is_open(Slot::Browse)
    }

    /// Room for a call to storage, which the request and its result share.
    pub(in crate::lan_service) fn call_storage(
        &self,
        slot: Slot,
        number: u64,
    ) -> Option<(Call, Arc<Reservation>)> {
        let memory = self.budget.reserve(match slot {
            Slot::Browse => LIST,
            Slot::Play | Slot::Command | Slot::Stop => COMMAND,
        })?;
        let call = Call {
            _held: self.orders.open(slot, number).ok()?,
            _memory: Some(Arc::clone(&memory)),
        };
        Some((call, memory))
    }

    /// Room for a command that needs nothing from storage.
    pub(in crate::lan_service) fn reserve_command(&self) -> Option<Arc<Reservation>> {
        self.budget.reserve(COMMAND)
    }

    /// Whether a command other than `stop` has to be refused, because an earlier
    /// command waits or has no answer from the player.
    pub(in crate::lan_service) fn command_waits(&self) -> bool {
        !self.is_free(Place::Command)
            || self.stop_waits()
            || self.orders.is_open(Slot::Command)
            || self.orders.is_open(Slot::Stop)
    }

    /// The caller has found the place free.
    pub(in crate::lan_service) fn put(&mut self, place: Place, job: Job<'a, B>) {
        let old = self.jobs[place as usize].replace(job);
        debug_assert!(old.is_none());
    }

    /// Ends a `play` that the player does not have yet, and gives its ID.
    pub(in crate::lan_service) fn drop_play(&mut self) -> Option<u32> {
        self.jobs[Place::Command as usize]
            .take_if(|job| matches!(job.stage, Stage::Preparing(_)))
            .map(|job| job.id)
    }

    /// Whether the request was in progress and has ended without effect.
    pub(in crate::lan_service) fn cancel(&mut self, id: u32) -> bool {
        self.jobs.iter_mut().any(|slot| {
            slot.take_if(|job| job.id == id && !matches!(job.stage, Stage::Handed(_)))
                .is_some()
        })
    }

    pub(in crate::lan_service) fn stop_waits(&self) -> bool {
        self.jobs
            .iter()
            .flatten()
            .any(|job| matches!(job.stage, Stage::Waiting))
    }

    /// Takes out the earliest `stop` that waits.
    pub(in crate::lan_service) fn take_stop(&mut self) -> Option<(Place, Job<'a, B>)> {
        let number = |flight: &Self, place: Place| {
            flight.jobs[place as usize]
                .as_ref()
                .filter(|job| matches!(job.stage, Stage::Waiting))
                .map(|job| job.number)
        };
        let (_, place) = [Place::Stop, Place::Other]
            .into_iter()
            .filter_map(|place| Some((number(self, place)?, place)))
            .min_by_key(|&(number, _)| number)?;
        Some((place, self.jobs[place as usize].take()?))
    }

    /// When the next request ends without a result.
    pub(in crate::lan_service) fn due(&self) -> Option<Instant> {
        self.jobs.iter().flatten().map(Job::due).min()
    }

    /// Takes out one request whose time is over. A command that the player already
    /// has gets an outcome: its answer, if that has come in the meantime.
    pub(in crate::lan_service) async fn expire(
        &mut self,
        now: Instant,
    ) -> Option<(u32, Option<Outcome>)> {
        let late = |job: &Job<'_, B>| job.due() <= now;
        let slot = self
            .jobs
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(late))?;
        let mut job = slot.take()?;
        if !matches!(job.stage, Stage::Handed(_)) {
            return Some((job.id, None));
        }
        let outcome = poll_fn(|cx| {
            Poll::Ready(match job.poll(cx) {
                Poll::Ready(Done::Answered(outcome)) => outcome,
                _ => Outcome::Unknown,
            })
        })
        .await;
        Some((job.id, Some(outcome)))
    }

    /// Waits until a stage of some request ends, and takes that request out.
    pub(in crate::lan_service) async fn done(&mut self) -> (Job<'a, B>, Done<B>) {
        poll_fn(|cx| {
            for slot in &mut self.jobs {
                let Some(job) = slot else { continue };
                if let Poll::Ready(done) = job.poll(cx) {
                    let job = slot.take().expect("polled request");
                    return Poll::Ready((job, done));
                }
            }
            Poll::Pending
        })
        .await
    }
}
